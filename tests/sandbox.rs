use std::collections::BTreeSet;
use std::ffi::{CStr, OsStr, OsString};
use std::fs::{self, DirBuilder};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::ptr::null_mut;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use ai_agent_manager::auth::set_password;
use ai_agent_manager::db::Db;
use ai_agent_manager::sandbox::{
    ALLOWED, Gate, PROXY_SOCKET, Reach, Sandbox, SandboxSpec, Secret, check, check_with, command,
    serve_proxy, start,
};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket, TcpStream, UnixListener, UnixStream};
use tokio::process::{Child, Command};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;

const TOKEN: &str = "not-a-real-token-5f1c";
/// Far more than anything here needs, so that a test fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(20);
/// A program that never ends. Bash itself stays, and with it the marker.
const FOREVER: &str = "echo ready; while :; do sleep 1; done";
/// The same without output, which would end it once nobody reads that any more.
const SILENT: &str = "while :; do sleep 1; done";

/// The folders of one agent, with a proxy listening in its channel folder.
struct Agent {
    tmp: TempDir,
    proxy: JoinHandle<()>,
}

impl Agent {
    fn new(allow: &[&str]) -> Agent {
        let tmp = TempDir::new().unwrap();
        for name in ["work", "claude", "channel", "data"] {
            let mut private = DirBuilder::new();
            private.mode(0o700).create(tmp.path().join(name)).unwrap();
        }
        fs::write(tmp.path().join("data/manager.db"), "private").unwrap();
        let listener = UnixListener::bind(tmp.path().join("channel").join(PROXY_SOCKET)).unwrap();
        let allow = allow.iter().map(|target| target.to_string()).collect();
        let gate = Gate::new(Reach::Exactly(allow), Vec::new());
        let proxy = tokio::spawn(serve_proxy(listener, Arc::new(gate)));
        Agent { tmp, proxy }
    }

    /// Bash stands in for Claude Code.
    fn spec(&self) -> SandboxSpec {
        SandboxSpec {
            claude_bin: PathBuf::from("/usr/bin/bash"),
            self_bin: self_bin().to_owned(),
            workspace: self.tmp.path().join("work"),
            claude_dir: self.tmp.path().join("claude"),
            channel_dir: self.tmp.path().join("channel"),
            time_zone: None,
        }
    }

    /// The command for a bash script. `$0` is `marker`.
    fn script(&self, script: &str, marker: &str) -> Command {
        let mut command = command(&self.spec(), &token(), &bash(script, marker));
        piped(&mut command);
        command
    }

    async fn run(&self, script: &str) -> Output {
        finish(self.script(script, "test")).await
    }

    /// A direct connection to the proxy, as from inside the sandbox.
    async fn connect(&self) -> UnixStream {
        UnixStream::connect(self.tmp.path().join("channel").join(PROXY_SOCKET))
            .await
            .unwrap()
    }

    /// Sends a request to the proxy and reads until it closes.
    async fn ask(&self, request: impl AsRef<[u8]>) -> String {
        let mut stream = self.connect().await;
        stream.write_all(request.as_ref()).await.unwrap();
        rest(&mut stream).await
    }

    /// A tunnel to `target` that has been accepted.
    async fn tunnel(&self, target: &str) -> UnixStream {
        let mut stream = self.connect().await;
        stream.write_all(&connect_to(target)).await.unwrap();
        assert!(established(&mut stream).await);
        stream
    }
}

fn token() -> Secret {
    Secret::SubscriptionToken(TOKEN.to_owned())
}

fn bash(script: &str, marker: &str) -> Vec<OsString> {
    ["-c", script, marker].map(OsString::from).to_vec()
}

fn piped(command: &mut Command) {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
}

fn launch(command: Command) -> Sandbox {
    start(command).unwrap()
}

async fn finish(command: Command) -> Output {
    let mut sandbox = launch(command);
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let (mut out, mut err) = (
        sandbox.stdout.take().unwrap(),
        sandbox.stderr.take().unwrap(),
    );
    let status = timeout(PATIENCE, async {
        let (out, err) = tokio::join!(out.read_to_end(&mut stdout), err.read_to_end(&mut stderr));
        out.unwrap();
        err.unwrap();
        sandbox.wait().await.unwrap()
    });
    let status = status.await.expect("the sandbox did not end");
    Output {
        status,
        stdout,
        stderr,
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn lines(text: &str) -> BTreeSet<&str> {
    text.lines().collect()
}

fn marker() -> String {
    format!("marker-{}", Uuid::new_v4().simple())
}

/// Every process on this computer that has `marker` in its arguments: its folder
/// in `/proc`, and the arguments.
fn processes(marker: &str) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    for entry in fs::read_dir("/proc").unwrap() {
        let folder = entry.unwrap().path();
        // Not a process, or one that has just ended.
        let Ok(arguments) = fs::read(folder.join("cmdline")) else {
            continue;
        };
        let arguments = String::from_utf8_lossy(&arguments).replace('\0', " ");
        if arguments.contains(marker) {
            found.push((folder, arguments));
        }
    }
    found
}

/// A field of `/proc/<pid>/stat`, counted from the one after the name: 0 is the
/// state, 2 the process group and 3 the session. Empty if the process has ended.
fn stat(folder: &Path, field: usize) -> String {
    let stat = fs::read_to_string(folder.join("stat")).unwrap_or_default();
    let (_, fields) = stat.rsplit_once(") ").unwrap_or_default();
    fields.split(' ').nth(field).unwrap_or_default().to_owned()
}

/// Whether this is a part of the sandbox itself, and not what runs in it.
fn is_machinery(arguments: &str) -> bool {
    !arguments.starts_with("/opt/claude ") && !arguments.starts_with("bash ")
}

/// Waits until a process with `marker` has been stopped by a signal.
async fn wait_for_stop(marker: &str) {
    let start = Instant::now();
    while !processes(marker)
        .iter()
        .any(|(folder, _)| stat(folder, 0) == "T")
    {
        assert!(start.elapsed() < PATIENCE, "nothing was stopped");
        sleep(Duration::from_millis(20)).await;
    }
    // The others that the signal reaches stop at the same time.
    sleep(Duration::from_millis(100)).await;
}

/// Two seconds are the limit that the plan sets.
async fn assert_none_left(marker: &str) {
    let start = Instant::now();
    while !processes(marker).is_empty() {
        let left = processes(marker);
        assert!(start.elapsed() < Duration::from_secs(2), "{left:?}");
        sleep(Duration::from_millis(20)).await;
    }
}

async fn read_line(stream: &mut (impl AsyncRead + Unpin)) -> String {
    let mut line = String::new();
    let mut reader = BufReader::with_capacity(1, stream);
    timeout(PATIENCE, reader.read_line(&mut line))
        .await
        .expect("no line came")
        .unwrap();
    line.trim_end().to_owned()
}

async fn rest(stream: &mut (impl AsyncRead + Unpin)) -> String {
    let mut rest = Vec::new();
    timeout(PATIENCE, stream.read_to_end(&mut rest))
        .await
        .expect("the connection stayed open")
        .unwrap();
    String::from_utf8(rest).unwrap()
}

fn connect_to(target: &str) -> Vec<u8> {
    format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").into_bytes()
}

/// Whether the proxy says, within a short time, that the tunnel is open.
async fn established(stream: &mut UnixStream) -> bool {
    let mut answer = [0; 39];
    let expected = b"HTTP/1.1 200 Connection Established\r\n\r\n";
    match timeout(Duration::from_millis(500), stream.read_exact(&mut answer)).await {
        Ok(read) => read.is_ok() && answer == *expected,
        Err(_) => false,
    }
}

/// A server on this computer that sends back what it receives.
async fn echo_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut read, mut write) = stream.split();
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
        }
    });
    port
}

/// Longer than a start usually takes, until the program runs.
const START: Duration = Duration::from_millis(25);

/// Runs `action` with `count` moments spread evenly over a start, on several
/// threads to save time. With many more, the starts would take longer than `START`.
fn at_moments<T: Send>(count: u32, action: impl AsyncFn(Duration) -> T + Sync) -> Vec<T> {
    const THREADS: u32 = 4;
    let work = |first: u32| {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let steps = (first..count).step_by(THREADS as usize);
        let moments = steps.map(|step| START * step / count);
        moments
            .map(|moment| runtime.block_on(action(moment)))
            .collect::<Vec<T>>()
    };
    let work = &work;
    std::thread::scope(|scope| {
        let threads: Vec<_> = (0..THREADS)
            .map(|first| scope.spawn(move || work(first)))
            .collect();
        threads
            .into_iter()
            .flat_map(|thread| thread.join().unwrap())
            .collect()
    })
}

/// Fails if anything with `marker` still runs after two seconds. Waits first,
/// because a process that has only just been forked does not show it yet.
async fn assert_all_gone(marker: &str) {
    sleep(Duration::from_secs(2)).await;
    let left = processes(marker);
    let shown = left.first();
    assert!(left.is_empty(), "{} left, such as {shown:?}", left.len());
}

/// Another process that starts sandboxes, as the app does, and can be killed.
struct App {
    process: Child,
    tmp: TempDir,
}

impl App {
    /// Returns when it is about to start `count` sandboxes at the same time.
    /// They share its stdin and stdout. `adapt` may change how the app itself
    /// is started.
    async fn new(
        script: &str,
        marker: &str,
        count: usize,
        adapt: impl FnOnce(&mut Command),
    ) -> App {
        let tmp = TempDir::new().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "app", "--ignored", "--nocapture"])
            // Its folders go in here, because it has no time to remove them.
            .env("TMPDIR", tmp.path())
            .env("APP_SCRIPT", script)
            .env("APP_MARKER", marker)
            .env("APP_COUNT", count.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // A sandbox that loses its app while it starts may complain.
            .stderr(Stdio::null())
            .kill_on_drop(true);
        adapt(&mut command);
        let mut process = command.spawn().unwrap();
        skip_to(process.stdout.as_mut().unwrap(), "starting").await;
        App { process, tmp }
    }

    async fn skip_to(&mut self, line: &str) {
        skip_to(self.process.stdout.as_mut().unwrap(), line).await;
    }

    async fn kill(&mut self) {
        self.process.kill().await.unwrap();
    }
}

async fn skip_to(stream: &mut (impl AsyncRead + Unpin), expected: &str) {
    loop {
        let line = read_line(stream).await;
        if line == expected {
            return;
        }
    }
}

/// Not a test, but the process of `App`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "only for use by other tests"]
async fn app() {
    let Ok(script) = std::env::var("APP_SCRIPT") else {
        return;
    };
    let marker = std::env::var("APP_MARKER").unwrap();
    let count = std::env::var("APP_COUNT").unwrap().parse().unwrap();
    let agent = Agent::new(&[]);
    let runtime = Handle::current();
    let together = Barrier::new(count);

    println!("\nstarting");
    std::thread::scope(|scope| {
        for _ in 0..count {
            scope.spawn(|| {
                let mut command = agent.script(&script, &marker);
                if let Some(bubblewrap) = std::env::var_os("APP_BUBBLEWRAP") {
                    command = with_bubblewrap(&command, &bubblewrap);
                }
                command.stdin(Stdio::inherit()).stdout(Stdio::inherit());
                command.stderr(Stdio::inherit());
                together.wait();
                let _runtime = runtime.enter();
                let _sandbox = launch(command);
                loop {
                    std::thread::park();
                }
            });
        }
    });
}

/// The same command with another Bubblewrap, which is an argument for the watcher.
fn with_bubblewrap(command: &Command, bubblewrap: &OsStr) -> Command {
    let command = command.as_std();
    let mut arguments = command.get_args();
    let watch = arguments.next().unwrap();
    assert!(Path::new(arguments.next().unwrap()).ends_with("bwrap"));
    let mut other = Command::new(command.get_program());
    other.arg(watch).arg(bubblewrap).args(arguments).env_clear();
    other.envs(
        command
            .get_envs()
            .filter_map(|(name, value)| Some((name, value?))),
    );
    other
}

// Isolation

#[tokio::test]
async fn sees_only_its_own_folders() {
    let agent = Agent::new(&[]);
    let outside = agent.tmp.path().display();

    let output = agent
        .run(&format!(
            "ls -A / | grep -v '^\\(bin\\|dev\\|lib\\|lib64\\|proc\\|usr\\)$'
             echo /home: $(ls -A /home /home/agent) $HOME
             echo /opt: $(ls -A /opt)
             echo /run: $(ls -A /run)
             echo /tmp: $(ls -A /tmp)
             echo in $PWD
             test -e {outside} && echo {outside} is visible
             for folder in work config run/manager; do echo $folder > /$folder/written; done"
        ))
        .await;

    assert_eq!(
        lines(&stdout(&output)),
        BTreeSet::from([
            "config",
            "home",
            "opt",
            "run",
            "tmp",
            "work",
            "/home: /home: agent /home/agent: /home/agent",
            "/opt: ai-agent-manager claude",
            "/run: manager",
            "/tmp:",
            "in /work",
        ]),
        "{}",
        stderr(&output)
    );
    for (folder, inside) in [
        ("work", "work"),
        ("claude", "config"),
        ("channel", "run/manager"),
    ] {
        let written = fs::read_to_string(agent.tmp.path().join(folder).join("written"));
        assert_eq!(written.unwrap().trim_end(), inside);
    }
}

#[tokio::test]
async fn cannot_change_the_programs_it_runs() {
    let agent = Agent::new(&[]);
    // The operator's own files, which only the read-only mount protects.
    let mut spec = agent.spec();
    spec.claude_bin = agent.tmp.path().join("claude-bin");
    let copied = std::process::Command::new("cp")
        .args([Path::new("/usr/bin/bash"), &spec.claude_bin])
        .status();
    assert!(copied.unwrap().success());
    let script = "for file in /opt/claude /opt/ai-agent-manager /usr/bin/bash; do
                      test -r $file && ! test -w $file && echo $file
                  done";
    let mut command = command(&spec, &token(), &bash(script, "test"));
    piped(&mut command);

    let output = finish(command).await;

    assert_eq!(
        stdout(&output),
        "/opt/claude\n/opt/ai-agent-manager\n/usr/bin/bash\n"
    );
}

#[tokio::test]
async fn shares_no_namespace_with_the_app() {
    let agent = Agent::new(&[]);
    let kinds = ["cgroup", "ipc", "mnt", "net", "pid", "user", "uts"];

    let output = agent
        .run(&format!(
            "for kind in {}; do readlink /proc/self/ns/$kind; done",
            kinds.join(" ")
        ))
        .await;

    let output = stdout(&output);
    assert_eq!(output.lines().count(), kinds.len());
    for (kind, inside) in kinds.iter().zip(output.lines()) {
        let outside = fs::read_link(format!("/proc/self/ns/{kind}")).unwrap();
        assert!(inside.starts_with(&format!("{kind}:[")), "{inside}");
        assert_ne!(inside, outside.to_str().unwrap());
    }
}

/// Both ends of a new terminal. Programs use the second one.
fn terminal() -> (OwnedFd, OwnedFd) {
    let (mut ours, mut theirs) = (0, 0);
    let (name, settings, size) = (null_mut(), null_mut(), null_mut());
    // SAFETY: the two numbers outlive the call, and the rest is optional.
    let opened = unsafe { libc::openpty(&mut ours, &mut theirs, name, settings, size) };
    assert_eq!(opened, 0);
    // SAFETY: just opened, and owned by nothing else.
    unsafe { (OwnedFd::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) }
}

/// Otherwise it could type commands for the shell that the app was started
/// from. Here it even gets that terminal as its stdin.
#[tokio::test]
async fn has_no_controlling_terminal() {
    let (_ours, theirs) = terminal();
    let script = r#"python3 -u -c "
import fcntl, os, termios
def attempt(name, action):
    try:
        action()
        print(name, 'worked')
    except OSError:
        print(name, 'failed')
print('terminal:', os.isatty(0))
attempt('open', lambda: os.open('/dev/tty', os.O_RDWR))
attempt('type', lambda: fcntl.ioctl(0, termios.TIOCSTI, b'x'))
if os.fork() == 0:
    os.setsid()
    attempt('take', lambda: fcntl.ioctl(0, termios.TIOCSCTTY, 1))
    os._exit(0)
os.wait()
""#;
    let take_terminal = || {
        // SAFETY: system calls that take no pointers.
        match unsafe { (libc::setsid(), libc::ioctl(0, libc::TIOCSCTTY, 0)) } {
            (1.., 0) => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    };
    let mut app = App::new(script, &marker(), 1, |app| {
        app.stdin(theirs);
        // SAFETY: only makes system calls, which are allowed after a fork.
        unsafe { app.pre_exec(take_terminal) };
    })
    .await;

    for expected in [
        "terminal: True",
        "open failed",
        "type failed",
        "take failed",
    ] {
        assert_eq!(
            read_line(app.process.stdout.as_mut().unwrap()).await,
            expected
        );
    }
}

/// What tells the outside that the app is gone is no business of the inside.
#[tokio::test]
async fn holds_only_its_own_files() {
    let agent = Agent::new(&[]);

    let output = stdout(
        &agent
            .run("ls /proc/$$/fd; readlink /proc/[0-9]*/fd/*")
            .await,
    );

    let (program, all) = output.split_at("0\n1\n2\n".len());
    assert_eq!(program, "0\n1\n2\n");
    let pipes: BTreeSet<_> = all
        .lines()
        .filter(|file| file.starts_with("pipe:"))
        .collect();
    // stdin, stdout and stderr.
    assert_eq!(pipes.len(), 3, "{all}");
}

#[tokio::test]
async fn files_open_in_the_app_are_closed() {
    let agent = Agent::new(&[]);
    let folder = fs::File::open(agent.tmp.path()).unwrap();
    // As inherited from whatever started the app: not closed on exec.
    // SAFETY: only copies a descriptor that is open.
    let inherited = unsafe { libc::fcntl(folder.as_raw_fd(), libc::F_DUPFD, 100) };
    assert!(inherited >= 100);

    let output = agent
        .run(&format!("cat /proc/self/fd/{inherited}/data/manager.db"))
        .await;

    assert_eq!(stdout(&output), "");
    let errors = stderr(&output);
    assert!(errors.contains("No such file or directory"), "{errors}");
}

#[tokio::test]
async fn direct_network_fails() {
    let agent = Agent::new(&[]);
    // Such as the app itself, or anything else that trusts this computer.
    let port = echo_server().await;

    let output = agent
        .run(&format!(
            "(exec 3<>/dev/tcp/1.1.1.1/443) && echo reached the internet
             (exec 3<>/dev/tcp/127.0.0.1/{port}) && echo reached the computer"
        ))
        .await;

    assert_eq!(stdout(&output), "");
    let errors = stderr(&output);
    assert!(errors.contains("Network is unreachable"), "{errors}");
    assert!(errors.contains("Connection refused"), "{errors}");
}

/// Not every kind of socket belongs to a network, so an own network is not enough.
/// Through one of the others, a program could reach a virtual machine, for example.
#[tokio::test]
async fn only_system_calls_that_stay_inside_work() {
    let agent = Agent::new(&[]);
    let calls = include_str!("fixtures/sandbox/system_calls.py");
    fs::write(agent.tmp.path().join("work/calls.py"), calls).unwrap();

    let output = agent.run("python3 calls.py").await;

    let expected = include_str!("fixtures/sandbox/system_calls.txt");
    assert_eq!(stdout(&output), expected, "{}", stderr(&output));
}

/// Asks the system for a keyring for this thread, so that the tests never touch that
/// of the operator, and puts a key with this name in it.
fn own_keyring_with(name: &CStr) {
    let keyring = libc::KEY_SPEC_SESSION_KEYRING;
    let secret = "secret";
    // SAFETY: the texts outlive the calls, and a null pointer means no name.
    unsafe {
        let join = libc::KEYCTL_JOIN_SESSION_KEYRING;
        let joined = libc::syscall(libc::SYS_keyctl, join, null_mut::<libc::c_char>());
        assert!(joined > 0, "{}", io::Error::last_os_error());
        let (kind, text) = (c"user".as_ptr(), secret.as_ptr());
        let key = libc::syscall(
            libc::SYS_add_key,
            kind,
            name.as_ptr(),
            text,
            secret.len(),
            keyring,
        );
        assert!(key > 0, "{}", io::Error::last_os_error());
    }
}

/// The app may have been started from a session with keys. Programs in a sandbox
/// could also leave some there for the next one.
#[tokio::test]
async fn the_keys_of_the_app_stay_outside() {
    own_keyring_with(c"ai-agent-manager-test");
    // In place of Bubblewrap, so that nothing else keeps it from the keys.
    let tmp = TempDir::new().unwrap();
    let search = include_str!("fixtures/sandbox/search_key.py");
    fs::write(tmp.path().join("search_key.py"), search).unwrap();
    let script = format!("exec python3 {}/search_key.py >&2", tmp.path().display());
    write_program(tmp.path(), "bwrap", &script);

    let bubblewrap = tmp.path().join("bwrap");
    let error = check_with(self_bin(), &bubblewrap, PATIENCE).await;

    let error = error.unwrap_err().to_string();
    assert!(error.ends_with("could not start: ENOKEY"), "{error}");
}

/// As on a kernel that has none: a sandbox cannot use the calls for them. There is
/// nothing to share then.
#[tokio::test]
async fn a_sandbox_starts_where_there_are_no_keyrings() {
    let watcher = "echo 'echo started' > bwrap; chmod +x bwrap; exec 5< <(sleep 60)
         export AGENT_MANAGER_LIFELINE=5
         /opt/ai-agent-manager sandbox-watch ./bwrap; echo $?";

    let output = Agent::new(&[]).run(watcher).await;

    assert_eq!(stdout(&output), "started\n0\n", "{}", stderr(&output));
}

#[tokio::test]
async fn nothing_starts_without_the_filter() {
    for arguments in [&["run", "0"][..], &["--", "/usr/bin/true"]] {
        let output = Command::new(self_bin())
            .arg("sandbox-init")
            .args(arguments)
            .stdin(Stdio::null())
            .output();
        let output = timeout(PATIENCE, output).await.unwrap().unwrap();

        let errors = stderr(&output);
        let expected = "the system calls of the sandbox are not filtered";
        assert!(errors.contains(expected), "{arguments:?}: {errors}");
        assert_eq!(output.status.code(), Some(1));
    }
}

#[tokio::test]
async fn the_list_of_keys_is_closed() {
    let output = Agent::new(&[]).run("cat /proc/keys").await;

    assert_eq!(stdout(&output), "");
    assert!(stderr(&output).contains("Permission denied"));
}

#[tokio::test]
async fn environment_holds_only_what_is_listed() {
    let agent = Agent::new(&[]);
    for (secret, variable) in [
        (token(), format!("CLAUDE_CODE_OAUTH_TOKEN={TOKEN}")),
        (
            Secret::ApiKey(TOKEN.to_owned()),
            format!("ANTHROPIC_API_KEY={TOKEN}"),
        ),
    ] {
        let mut spec = agent.spec();
        spec.claude_bin = PathBuf::from("/usr/bin/env");
        let mut command = command(&spec, &secret, &[]);
        piped(&mut command);

        let output = stdout(&finish(command).await);

        let mut expected = BTreeSet::from([
            "HOME=/home/agent",
            "PATH=/usr/bin:/bin",
            "CLAUDE_CONFIG_DIR=/config",
            "HTTPS_PROXY=http://127.0.0.1:3128",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1",
            // Set by Bubblewrap itself.
            "PWD=/work",
        ]);
        expected.insert(&variable);
        assert_eq!(lines(&output), expected);
    }
}

#[tokio::test]
async fn the_sandbox_has_the_time_zone_that_it_is_given() {
    let agent = Agent::new(&[]);
    for (zone, difference) in [(Some("Asia/Tokyo"), "+0900"), (None, "+0000")] {
        let mut spec = agent.spec();
        spec.time_zone = zone.map(str::to_owned);
        let script = "date -d 2026-07-01T00:00:00Z +%z; echo ${TZ-none}";
        let mut command = command(&spec, &token(), &bash(script, "test"));
        piped(&mut command);

        let output = stdout(&finish(command).await);

        assert_eq!(
            output,
            format!("{difference}\n{}\n", zone.unwrap_or("none"))
        );
    }
}

#[tokio::test]
async fn secret_is_not_in_arguments() {
    let agent = Agent::new(&[]);
    let marker = marker();
    let script = "echo $CLAUDE_CODE_OAUTH_TOKEN; read";
    let secret = token();
    let mut command = command(&agent.spec(), &secret, &bash(script, &marker));
    piped(&mut command);

    let mut sandbox = launch(command);
    // The program has it, so it did travel.
    let seen = read_line(sandbox.stdout.as_mut().unwrap()).await;
    let processes = processes(&marker);

    assert_eq!(seen, TOKEN);
    // The watcher, Bubblewrap twice, `sandbox-init` and the program.
    assert_eq!(processes.len(), 5, "{processes:#?}");
    for (_, arguments) in processes {
        assert!(!arguments.contains(TOKEN), "{arguments}");
    }
}

#[test]
fn secret_is_not_shown() {
    for (secret, shown) in [
        (token(), "SubscriptionToken"),
        (Secret::ApiKey(TOKEN.to_owned()), "ApiKey"),
    ] {
        for text in [format!("{secret:?}"), format!("{secret:#?}")] {
            assert!(text.contains(shown), "{text}");
            assert!(!text.contains(TOKEN), "{text}");
        }
    }
}

// Start and end

#[tokio::test]
async fn exit_code_is_passed_on() {
    let agent = Agent::new(&[]);

    assert_eq!(agent.run("exit 7").await.status.code(), Some(7));
    assert_eq!(agent.run("exit 0").await.status.code(), Some(0));
    let killed = agent.run("kill -KILL $$").await;
    assert_eq!(killed.status.code(), Some(128 + 9));
}

#[tokio::test]
async fn an_updated_claude_is_used_at_the_next_start() {
    let agent = Agent::new(&[]);
    let link = agent.tmp.path().join("claude-link");
    let mut spec = agent.spec();
    spec.claude_bin = link.clone();

    for program in ["/usr/bin/bash", "/usr/bin/env"] {
        let _ = fs::remove_file(&link);
        symlink(program, &link).unwrap();
        let command = command(&spec, &token(), &[]);
        let real = fs::canonicalize(program).unwrap();
        assert!(
            command
                .as_std()
                .get_args()
                .any(|argument| argument == real.as_os_str()),
            "{program}"
        );
    }
}

#[tokio::test]
async fn sandbox_ends_with_the_app() {
    let marker = marker();
    let mut app = App::new(FOREVER, &marker, 1, |_| ()).await;
    app.skip_to("ready").await;
    assert!(!processes(&marker).is_empty());

    app.kill().await;

    assert_none_left(&marker).await;
}

/// For the moments of its start at which Bubblewrap does not yet end with its
/// parent, and cannot run anything inside that would.
#[tokio::test]
async fn a_bubblewrap_stuck_in_its_start_ends_with_the_app() {
    let marker = marker();
    let bin = TempDir::new().unwrap();
    write_program(bin.path(), "bwrap", &format!("echo stuck; {SILENT}"));
    let mut app = App::new(SILENT, &marker, 1, |app| {
        app.env("APP_BUBBLEWRAP", bin.path().join("bwrap"));
    })
    .await;
    app.skip_to("stuck").await;
    assert!(!processes(&marker).is_empty());

    app.kill().await;

    assert_all_gone(&marker).await;
}

/// Kills the app at `count` moments while it starts a sandbox.
async fn kill_apps_while_they_start(count: u32) {
    let marker = marker();
    // Kept until the end, because a sandbox does not start without its folders.
    let _folders = at_moments(count, async |moment| {
        let mut app = App::new(SILENT, &marker, 1, |_| ()).await;
        // Blocks, because the timers of the runtime are too coarse.
        std::thread::sleep(moment);
        app.kill().await;
        app.tmp
    });
    assert_all_gone(&marker).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sandbox_that_is_starting_ends_with_the_app() {
    kill_apps_while_they_start(100).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes a minute"]
async fn a_sandbox_that_is_starting_ends_with_the_app_at_any_moment() {
    kill_apps_while_they_start(5000).await;
}

#[tokio::test]
async fn nothing_outlives_the_program() {
    let agent = Agent::new(&[]);
    let marker = marker();
    let script = format!("setsid bash -c '{FOREVER}' $0 & read -t 0.3; exit 3");

    let mut sandbox = launch(agent.script(&script, &marker));
    assert_eq!(read_line(sandbox.stdout.as_mut().unwrap()).await, "ready");
    let status = timeout(PATIENCE, sandbox.wait()).await.unwrap().unwrap();

    assert_eq!(status.code(), Some(3));
    assert_none_left(&marker).await;
}

#[tokio::test]
async fn a_dropped_sandbox_ends() {
    let agent = Agent::new(&[]);
    let marker = marker();
    let mut sandbox = launch(agent.script(FOREVER, &marker));
    assert_eq!(read_line(sandbox.stdout.as_mut().unwrap()).await, "ready");

    drop(sandbox);

    assert_none_left(&marker).await;
}

/// One signal to the group ends all of the sandbox, whatever it is doing. The
/// program is not in the group, because it could send a signal to it as well.
#[tokio::test]
async fn only_the_machinery_is_in_the_group_of_the_watcher() {
    let agent = Agent::new(&[]);
    let marker = marker();
    let mut sandbox = launch(agent.script(FOREVER, &marker));
    assert_eq!(read_line(sandbox.stdout.as_mut().unwrap()).await, "ready");

    let (machinery, program): (Vec<_>, Vec<_>) = processes(&marker)
        .into_iter()
        .partition(|(_, arguments)| is_machinery(arguments));
    let group = stat(&machinery[0].0, 2);

    // The watcher, Bubblewrap twice and `sandbox-init`.
    assert_eq!(machinery.len(), 4);
    assert!(machinery.iter().all(|(folder, _)| stat(folder, 2) == group));
    assert_eq!(program.len(), 1);
    assert_ne!(stat(&program[0].0, 2), group);
    // In the same session, it could move back into the group.
    assert_ne!(stat(&program[0].0, 3), stat(&machinery[0].0, 3));
}

/// Leaves a process in a session of its own, and then stops everything that a
/// signal to its own group reaches.
const STOPPING: &str = "setsid bash -c 'while :; do sleep 1; done' $0 & sleep 0.2; kill -STOP 0";

#[tokio::test]
async fn a_program_that_stops_its_group_ends_with_the_app() {
    let marker = marker();
    let mut app = App::new(STOPPING, &marker, 1, |_| ()).await;
    wait_for_stop(&marker).await;

    app.kill().await;

    assert_all_gone(&marker).await;
}

#[tokio::test]
async fn a_program_that_stops_its_group_ends_when_dropped() {
    let agent = Agent::new(&[]);
    let marker = marker();
    let sandbox = launch(agent.script(STOPPING, &marker));
    wait_for_stop(&marker).await;

    drop(sandbox);

    assert_all_gone(&marker).await;
}

/// 0 is the group of the sender, -1 everything that it can see, and 1 the inner
/// half of Bubblewrap.
#[tokio::test]
async fn no_signal_from_inside_stops_what_ends_the_sandbox() {
    for target in ["0", "-1", "1"] {
        let marker = marker();
        let script = format!("kill -STOP -- {target}; kill -STOP $$");
        let mut app = App::new(&script, &marker, 1, |_| ()).await;
        wait_for_stop(&marker).await;

        let stopped: Vec<_> = processes(&marker)
            .into_iter()
            .filter(|(folder, arguments)| {
                let outside = arguments.contains("bwrap ");
                outside && stat(folder, 0) == "T"
            })
            .collect();
        assert!(stopped.is_empty(), "{target}: {stopped:?}");

        app.kill().await;
        assert_all_gone(&marker).await;
    }
}

#[tokio::test]
async fn a_program_that_kills_its_group_ends_only_that() {
    let agent = Agent::new(&[]);
    for (signal, code) in [("KILL", 128 + 9), ("TERM", 128 + 15)] {
        let script = format!(
            "setsid bash -c 'kill -{signal} 0'; echo $?
             kill -{signal} 0
             echo not reached"
        );

        let output = agent.run(&script).await;

        assert_eq!(stdout(&output), format!("{code}\n"));
        assert_eq!(output.status.code(), Some(code), "{:?}", output.status);
    }
}

/// Drops a sandbox at `count` moments while it starts.
async fn drop_sandboxes_while_they_start(count: u32) {
    let agent = Agent::new(&[]);
    let marker = marker();
    at_moments(count, async |moment| {
        let sandbox = launch(agent.script(SILENT, &marker));
        // Blocks, because the timers of the runtime are too coarse.
        std::thread::sleep(moment);
        drop(sandbox);
    });
    assert_all_gone(&marker).await;
}

/// Bubblewrap needs a few milliseconds to set itself up. Until then, not every
/// part of it ends with the others.
#[tokio::test(flavor = "multi_thread")]
async fn a_sandbox_dropped_while_it_starts_ends() {
    drop_sandboxes_while_they_start(1000).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes a minute"]
async fn a_sandbox_dropped_at_any_moment_ends() {
    drop_sandboxes_while_they_start(20_000).await;
}

/// Neither may hold on to what tells the other that its owner is gone.
#[tokio::test(flavor = "multi_thread")]
async fn sandboxes_started_together_end_separately() {
    let (first, second) = (marker(), marker());
    let script = "echo ready; while read line; do echo $line; done";
    let agent = Agent::new(&[]);
    let together = Barrier::new(2);
    let runtime = Handle::current();
    let begin = |marker: &str| {
        let command = agent.script(script, marker);
        let _runtime = runtime.enter();
        together.wait();
        launch(command)
    };
    let (dropped, mut kept) = std::thread::scope(|scope| {
        let dropped = scope.spawn(|| begin(&first));
        let kept = scope.spawn(|| begin(&second));
        (dropped.join().unwrap(), kept.join().unwrap())
    });
    assert_eq!(read_line(kept.stdout.as_mut().unwrap()).await, "ready");

    drop(dropped);

    assert_all_gone(&first).await;
    let input = kept.stdin.as_mut().unwrap();
    input.write_all(b"still here\n").await.unwrap();
    let answer = read_line(kept.stdout.as_mut().unwrap()).await;
    assert_eq!(answer, "still here");
}

#[tokio::test]
async fn sandboxes_started_together_end_with_the_app() {
    let marker = marker();
    let mut app = App::new(FOREVER, &marker, 8, |_| ()).await;
    for _ in 0..8 {
        app.skip_to("ready").await;
    }

    app.kill().await;

    assert_all_gone(&marker).await;
}

/// Such as by the system, when memory runs out.
#[tokio::test]
async fn nothing_is_left_when_something_else_kills_bubblewrap() {
    let tmp = TempDir::new().unwrap();
    // Without stderr, because the check would wait for that too.
    let half = format!("({SILENT}) 2> /dev/null & kill -KILL $$");
    write_program(tmp.path(), "bwrap", &half);
    let bubblewrap = tmp.path().join("bwrap");

    let failed = check_with(self_bin(), &bubblewrap, PATIENCE).await;

    assert!(failed.is_err());
    assert_all_gone(bubblewrap.to_str().unwrap()).await;
}

#[tokio::test]
async fn a_killed_sandbox_ends() {
    let agent = Agent::new(&[]);
    let marker = marker();
    let mut sandbox = launch(agent.script(FOREVER, &marker));
    assert_eq!(read_line(sandbox.stdout.as_mut().unwrap()).await, "ready");

    sandbox.kill();

    let status = timeout(PATIENCE, sandbox.wait()).await.unwrap().unwrap();
    assert!(!status.success());
    assert_none_left(&marker).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sandbox_outlives_the_thread_that_asked_for_it() {
    let agent = Agent::new(&[]);
    let script = agent.script("echo ready; read line; echo $line", "test");
    let runtime = Handle::current();

    // Waits for the program, because until then nothing may have asked yet for
    // the signal that the end of a parent sends.
    let asking = std::thread::spawn(move || {
        runtime.block_on(async {
            let mut sandbox = launch(script);
            assert_eq!(read_line(sandbox.stdout.as_mut().unwrap()).await, "ready");
            sandbox
        })
    });
    let mut sandbox = asking.join().unwrap();
    sleep(Duration::from_millis(300)).await;

    let input = sandbox.stdin.as_mut().unwrap();
    let sent = input.write_all(b"still here\n").await;
    assert!(sent.is_ok(), "{:?}", sandbox.wait().await);
    let answer = read_line(sandbox.stdout.as_mut().unwrap()).await;
    assert_eq!(answer, "still here");
}

#[tokio::test]
async fn nothing_starts_without_a_way_to_the_proxy() {
    let agent = Agent::new(&[]);

    // A second `sandbox-init` finds the port taken by the first.
    let taken = agent
        .run("/opt/ai-agent-manager sandbox-init -- /usr/bin/echo started")
        .await;
    fs::remove_file(agent.tmp.path().join("channel").join(PROXY_SOCKET)).unwrap();
    let unreachable = agent.run("echo started").await;

    for (output, reason) in [
        (taken, "cannot listen on 127.0.0.1:3128"),
        (unreachable, "cannot reach the proxy"),
    ] {
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(stdout(&output), "");
        assert!(stderr(&output).contains(reason), "{}", stderr(&output));
    }
}

// The proxy

/// What a script in the sandbox gets for `request`, sent to `HTTPS_PROXY`.
async fn through_the_sandbox(agent: &Agent, request: &str) -> String {
    let script = format!(
        "exec 3<>/dev/tcp/127.0.0.1/3128
         printf '{request}' >&3
         cat <&3"
    );
    let output = agent.run(&script).await;
    assert_eq!(stderr(&output), "");
    stdout(&output)
}

fn assert_refused(answer: &str) {
    assert!(answer.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{answer}");
}

#[tokio::test]
async fn proxy_refuses_other_hosts() {
    assert_eq!(ALLOWED, ["api.anthropic.com:443"]);
    let agent = Agent::new(ALLOWED);

    let request = "CONNECT example.com:443 HTTP/1.1\\r\\n\\r\\n";
    assert_refused(&through_the_sandbox(&agent, request).await);

    for target in [
        "example.com:443",
        "api.anthropic.com.example.com:443",
        "example.com.api.anthropic.com:443",
        "xapi.anthropic.com:443",
        "api.anthropic.com.:443",
        "api.anthropic.com:443@example.com:443",
        "example.com:443#api.anthropic.com:443",
        "",
    ] {
        assert_refused(&agent.ask(connect_to(target)).await);
    }
}

#[tokio::test]
async fn proxy_refuses_other_ports_and_plain_http() {
    let port = echo_server().await;
    let allowed = format!("127.0.0.1:{port}");
    let agent = Agent::new(&[&allowed]);

    let request = format!("GET http://{allowed}/ HTTP/1.1\\r\\nHost: {allowed}\\r\\n\\r\\n");
    assert_refused(&through_the_sandbox(&agent, &request).await);

    let mut post = format!("POST http://{allowed}/ HTTP/1.1\r\n\r\n").into_bytes();
    // More than the connection holds, so the answer comes before it is all sent.
    post.resize(1024 * 1024, b'x');
    assert_refused(&agent.ask(post).await);

    for request in [
        "CONNECT 127.0.0.1:80 HTTP/1.1\r\n\r\n".to_owned(),
        "CONNECT 127.0.0.1 HTTP/1.1\r\n\r\n".to_owned(),
        format!("CONNECT {allowed}0 HTTP/1.1\r\n\r\n"),
        format!("CONNECT  {allowed} HTTP/1.1\r\n\r\n"),
        format!("CONNECT {allowed}\r\n\r\n"),
        format!("connect {allowed} HTTP/1.1\r\n\r\n"),
        format!("GET {allowed} HTTP/1.1\r\n\r\n"),
        format!("GET / HTTP/1.1\r\nHost: {allowed}\r\n\r\n"),
        format!("GET / HTTP/1.1\r\nCONNECT {allowed} HTTP/1.1\r\n\r\n"),
        "\r\n\r\n".to_owned(),
    ] {
        assert_refused(&agent.ask(&request).await);
    }
    let invalid = [b"CONNECT \xff".as_slice(), &connect_to(&allowed)].concat();
    assert_refused(&agent.ask(invalid).await);
}

#[tokio::test]
async fn allowed_host_is_tunnelled() {
    let port = echo_server().await;
    let agent = Agent::new(&[&format!("localhost:{port}")]);

    let output = agent
        .run(&format!(
            "exec 3<>/dev/tcp/127.0.0.1/3128
             printf 'CONNECT LocalHost:{port} HTTP/1.1\\r\\nHost: x\\r\\n\\r\\n' >&3
             read -r status <&3; echo $status
             read -r empty <&3
             for word in one two; do echo $word >&3; read -r back <&3; echo $back; done"
        ))
        .await;

    assert_eq!(
        stdout(&output),
        "HTTP/1.1 200 Connection Established\r\none\ntwo\n",
        "{}",
        stderr(&output)
    );
}

#[tokio::test]
async fn bytes_sent_with_the_request_go_into_the_tunnel() {
    let port = echo_server().await;
    let target = format!("127.0.0.1:{port}");
    let agent = Agent::new(&[&target]);
    let mut stream = agent.connect().await;

    let request = [connect_to(&target), b"early\n".to_vec()].concat();
    stream.write_all(&request).await.unwrap();

    assert!(established(&mut stream).await);
    assert_eq!(read_line(&mut stream).await, "early");
}

#[tokio::test]
async fn an_unreachable_allowed_host_is_reported() {
    // Bound until the end, so that nobody else gets the port, and nothing listens there.
    let bound = TcpSocket::new_v4().unwrap();
    bound.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let target = bound.local_addr().unwrap().to_string();
    let agent = Agent::new(&[&target]);

    let answer = agent.ask(connect_to(&target)).await;

    assert!(
        answer.starts_with("HTTP/1.1 502 Bad Gateway\r\n"),
        "{answer}"
    );
}

#[tokio::test]
async fn a_long_request_head_is_refused() {
    let port = echo_server().await;
    let target = format!("127.0.0.1:{port}");
    let agent = Agent::new(&[&target]);
    let head = |length: usize| {
        let mut head = format!("CONNECT {target} HTTP/1.1\r\nX: ").into_bytes();
        head.resize(length - 4, b'x');
        head.extend(b"\r\n\r\n");
        head
    };

    let mut longest = agent.connect().await;
    longest.write_all(&head(8 * 1024)).await.unwrap();
    assert!(established(&mut longest).await);
    assert_refused(&agent.ask(head(8 * 1024 + 1)).await);
    // Refused without waiting for an end.
    assert_refused(&agent.ask(vec![b'x'; 8 * 1024]).await);
}

/// The clock jumps to the next timer whenever everything is waiting.
#[tokio::test(start_paused = true)]
async fn a_slow_request_head_is_cut_off() {
    let agent = Agent::new(&[]);
    let mut stream = agent.connect().await;
    let start = Instant::now();

    // Something arrives all the time, but never the end.
    for _ in 0..9 {
        stream.write_all(b"X").await.unwrap();
        sleep(Duration::from_secs(1)).await;
    }
    // Without a timer of its own, which would move the clock.
    let _ = stream.read_to_end(&mut Vec::new()).await;

    let elapsed = start.elapsed().as_secs();
    assert!((10..=11).contains(&elapsed), "{elapsed}");
}

#[tokio::test]
async fn a_tunnel_ends_when_either_side_does() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = listener.local_addr().unwrap().to_string();
    let agent = Agent::new(&[&target]);
    let pair = async || {
        let inside = agent.tunnel(&target).await;
        let (outside, _): (TcpStream, _) = listener.accept().await.unwrap();
        (inside, outside)
    };

    let (inside, mut outside) = pair().await;
    drop(inside);
    assert_eq!(rest(&mut outside).await, "");

    let (mut inside, mut outside) = pair().await;
    outside.write_all(b"last words").await.unwrap();
    drop(outside);
    assert_eq!(rest(&mut inside).await, "last words");

    // One direction is enough, even if the other could go on.
    let (mut inside, mut outside) = pair().await;
    inside.shutdown().await.unwrap();
    assert_eq!(rest(&mut outside).await, "");
    assert_eq!(rest(&mut inside).await, "");
}

#[tokio::test]
async fn open_tunnels_end_with_the_proxy() {
    let port = echo_server().await;
    let target = format!("127.0.0.1:{port}");
    let agent = Agent::new(&[&target]);
    let mut unfinished = agent.connect().await;
    unfinished.write_all(b"CONNECT").await.unwrap();
    // Accepted in order, so the unfinished one is being served too.
    let mut stream = agent.tunnel(&target).await;

    agent.proxy.abort();

    assert_eq!(rest(&mut stream).await, "");
    assert_eq!(rest(&mut unfinished).await, "");
}

#[tokio::test]
async fn connections_are_limited() {
    let port = echo_server().await;
    let target = format!("127.0.0.1:{port}");
    let agent = Agent::new(&[&target]);
    let mut open = Vec::new();
    for _ in 0..64 {
        open.push(agent.tunnel(&target).await);
    }

    let mut waiting = agent.connect().await;
    waiting.write_all(&connect_to(&target)).await.unwrap();
    assert!(!established(&mut waiting).await);

    open.pop();
    assert!(established(&mut waiting).await);
}

/// Writes a shell script, from another process: a file that is still open for
/// writing here could not be run.
fn write_program(folder: &Path, name: &str, script: &str) {
    let write = "printf '#!/bin/sh\\n%s\\n' \"$2\" > \"$1\"; chmod +x \"$1\"";
    let written = std::process::Command::new("sh")
        .args(["-c", write, "sh", name, script])
        .current_dir(folder)
        .status();
    assert!(written.unwrap().success());
}

// The check at startup

fn self_bin() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_ai-agent-manager"))
}

#[tokio::test]
async fn check_passes_with_bubblewrap() {
    check(self_bin()).await.unwrap();
}

#[tokio::test]
async fn check_reports_a_missing_bubblewrap() {
    let missing = Path::new("/nonexistent/bwrap");

    let error = check_with(self_bin(), missing, PATIENCE).await.unwrap_err();

    let expected = "Bubblewrap is required and could not start: \
                    cannot run /nonexistent/bwrap: No such file or directory (os error 2)";
    assert_eq!(error.to_string(), expected);
}

#[tokio::test]
async fn check_does_not_wait_forever() {
    let tmp = TempDir::new().unwrap();
    write_program(tmp.path(), "bwrap", SILENT);
    let hanging = tmp.path().join("bwrap");

    let checking = check_with(self_bin(), &hanging, Duration::from_secs(1));
    let error = timeout(PATIENCE, checking)
        .await
        .expect("the check went on");

    let error = error.unwrap_err().to_string();
    assert!(error.ends_with("no answer after 1 seconds"), "{error}");
    // The folder is in the arguments of what was started.
    assert_none_left(hanging.to_str().unwrap()).await;
}

#[tokio::test]
async fn serve_needs_bubblewrap() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    fs::create_dir(&data).unwrap();
    let db = Db::open(&data.join("manager.db")).unwrap();
    set_password(&db, "correct horse").await.unwrap();
    write_program(tmp.path(), "bwrap", "echo no namespaces today >&2; exit 1");

    // Only for the app, this one is in the place of the right one. Nothing else would do,
    // because the app does not look for it anywhere else.
    let serve = Command::new("/usr/bin/bwrap")
        .args(["--dev-bind", "/", "/", "--ro-bind"])
        .args([&tmp.path().join("bwrap"), Path::new("/usr/bin/bwrap")])
        .args([env!("CARGO_BIN_EXE_ai-agent-manager"), "serve"])
        .env("HOME", tmp.path())
        .env("AGENT_MANAGER_DATA_DIR", &data)
        .env("AGENT_MANAGER_AGENTS_DIR", tmp.path().join("agents"))
        .env("AGENT_MANAGER_PORT", "0")
        .env("AGENT_MANAGER_TPM", tmp.path().join("no-tpm"))
        .env_remove("AGENT_MANAGER_ALLOWED_HOSTS")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = timeout(PATIENCE, serve).await.expect("it started").unwrap();

    assert_eq!(output.status.code(), Some(1));
    let errors = stderr(&output);
    let message = "Bubblewrap is required and could not start: no namespaces today";
    assert!(errors.contains(message), "{errors}");
}
