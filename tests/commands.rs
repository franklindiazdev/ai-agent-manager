//! Commands of agents in their sandbox: what they run, and how they start and end.
//!
//! All tests of commands need Bubblewrap and the user services of systemd, Bash,
//! Python, Git and SSH. They open no connection to anything outside this computer,
//! also if a rule is missing.

use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use ai_agent_manager::commands::{self, Program, chrome, run};
use ai_agent_manager::sandbox::{Gate, Reach, Visit};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

use common::PATIENCE;
use common::commands::{
    Agent, END, ID, MEGABYTE, assert_goes, assert_none_left, marker, mode, processes, scope,
};

mod common;

// What it runs

#[tokio::test]
async fn a_command_runs_in_the_working_folder() {
    let agent = Agent::new();
    fs::write(agent.work_dir.join("there"), "from outside\n").unwrap();

    let finished = agent
        .run("pwd; cat there; echo made > made; mkdir folder")
        .await;

    let place = agent.work_dir.display();
    assert_eq!(finished.output, format!("{place}\nfrom outside\n"));
    assert_eq!((finished.exit_code, finished.limit), (Some(0), None));
    assert!(finished.duration < PATIENCE && finished.visits.is_empty());
    let made = agent.work_dir.join("made");
    assert_eq!(fs::read_to_string(&made).unwrap(), "made\n");
    let owner = |path: &Path| fs::metadata(path).unwrap().uid();
    assert_eq!(owner(&made), owner(&agent.root));
    // As usual, and not only for the operator as the files of the app are. A
    // website, for example, is read by another account.
    assert_eq!(mode(&made), 0o644);
    assert_eq!(mode(&agent.work_dir.join("folder")), 0o755);
}

#[tokio::test]
async fn a_command_runs_as_it_was_written() {
    let agent = Agent::with_work_dir(r#"Año  "nuevo" d'or $HOME"#);
    let place = format!("{}\n", agent.work_dir.display());
    let heredoc = "cat <<'END'\n$HOME `date` \"q\" \\n\n  it's\nEND\necho after";
    let quotes = r#"echo "it's" 'a "test"' $((1 + 1))"#;
    let no_input = "cat; read line || echo end; test -t 0 || echo none";
    for (command, output, code) in [
        ("pwd", &*place, 0),
        (quotes, "it's a \"test\" 2\n", 0),
        ("echo one\necho two\n", "one\ntwo\n", 0),
        (heredoc, "$HOME `date` \"q\" \\n\n  it's\nafter\n", 0),
        ("-x() { echo \"minus $1\"; }\n-x y", "minus y\n", 0),
        ("--version() { echo own; }; --version", "own\n", 0),
        ("touch 'ñ  \"x\"'; ls", "ñ  \"x\"\n", 0),
        ("[[ a == [a-c] ]] && echo Bash", "Bash\n", 0),
        ("", "", 0),
        ("exit 7", "", 7),
        ("false", "", 1),
        ("kill -KILL $$", "", 128 + 9),
        (no_input, "end\nnone\n", 0),
    ] {
        let finished = agent.run(command).await;

        assert_eq!(finished.output, output, "{command}");
        assert_eq!(finished.exit_code, Some(code), "{command}");
        assert_eq!(finished.limit, None, "{command}");
    }

    // If Bash took it for an option of its own, this would say something else.
    let finished = agent.run("-c 'echo no'").await;
    let output = &finished.output;
    assert!(output.contains("-c: command not found"), "{output}");
    assert_eq!(finished.exit_code, Some(127));
}

#[tokio::test]
async fn output_and_errors_keep_their_order() {
    let script = "for n in 1 2 3; do echo out $n; echo err $n >&2; done; python3 -c '
import os
os.write(2, b\"err 4\\n\"); os.write(1, b\"out 4\\n\")'";

    let finished = Agent::new().run(script).await;

    let expected = "out 1\nerr 1\nout 2\nerr 2\nout 3\nerr 3\nerr 4\nout 4\n";
    assert_eq!(finished.output, expected);
}

#[tokio::test]
async fn output_that_is_not_text_is_readable() {
    let finished = Agent::new().run(r"printf '\xff\x00ok\xc3'").await;

    assert_eq!(finished.output, "\u{fffd}\u{fffd}ok\u{fffd}");
}

#[tokio::test]
async fn a_long_output_keeps_its_start_and_end() {
    // 55 MB.
    let finished = Agent::new().run("seq 7000000").await;

    let output = &finished.output;
    assert!(output.starts_with("1\n2\n3\n"), "{}", &output[..50]);
    assert!(output.ends_with("\n6999999\n7000000\n"));
    let note = "[... 54,858,896 characters left out ...]";
    let left_out = finished.left_out.as_ref().unwrap();
    assert_eq!(left_out.characters, 54_858_896);
    assert_eq!(output[left_out.note.clone()].trim_matches('\n'), note);
    assert!(output.chars().count() < 30_100);
    assert_eq!(finished.exit_code, Some(0));
    let duration = finished.duration;
    assert!(duration < Duration::from_secs(5), "{duration:?}");
}

/// Serves a page on port 8000, and makes the file `listening` when it is ready.
fn write_server(agent: &Agent) {
    let server = include_str!("fixtures/commands/serve.py");
    fs::write(agent.work_dir.join("server.py"), server).unwrap();
}

#[tokio::test]
async fn a_server_and_its_client_work_in_one_command() {
    let agent = Agent::new();
    write_server(&agent);

    let finished = agent
        .run(
            "python3 server.py &
             until [ -e listening ]; do sleep 0.01; done
             for host in 127.0.0.1 localhost; do
                 python3 -c \"import urllib.request as r
print(r.urlopen('http://$host:8000/').status)\"
             done",
        )
        .await;

    assert_eq!(finished.output, "200\n200\n");
}

#[tokio::test]
async fn a_browser_opens_a_page_of_the_same_command() {
    let agent = Agent::new();
    let Some(browser) = chrome() else {
        let finished = agent.run("type chrome").await;
        assert_ne!(finished.exit_code, Some(0), "{}", finished.output);
        return;
    };
    assert!(browser.program.is_file());
    write_server(&agent);
    let mut job = agent.job(
        "python3 server.py &
         until [ -e listening ]; do sleep 0.01; done
         chrome --virtual-time-budget=6000 --dump-dom http://127.0.0.1:8000/ 2> /dev/null",
    );
    job.limits.processes = 512;
    job.limits.memory = 2048 * MEGABYTE;
    // What the browser asks for by itself goes nowhere.
    let nothing_found = |_: &str, _| Vec::new();
    job.gate = Some(Gate::with_lookup(Reach::Public, Vec::new(), nothing_found));

    let finished = agent.finish(job).await;

    // Only the script of the page has put this there.
    assert!(finished.output.contains(">42<"), "{finished:?}");
}

/// It comes from a folder that the command does not see.
#[tokio::test]
async fn obscura_is_there_with_the_proxy_and_stealth() {
    for (stealth, internet) in [(false, true), (true, true), (true, false)] {
        let mut agent = Agent::new();
        let downloads = agent.root.join("home/Downloads");
        fs::create_dir(&downloads).unwrap();
        for name in ["obscura", "obscura-worker"] {
            let program = "#!/bin/sh\necho \"$0 $*\"\n";
            fs::write(downloads.join(name), program).unwrap();
            fs::set_permissions(downloads.join(name), Permissions::from_mode(0o755)).unwrap();
        }
        agent.config.obscura_bin = Some(downloads.join("obscura"));
        agent.config.stealth = stealth;
        let mut job = agent.job(&format!(
            "obscura fetch 'http://a.example/ b'
             ls /opt/obscura; /opt/obscura/obscura-worker
             echo changed >> /opt/obscura/obscura || ls {} || echo $HTTP_PROXY",
            downloads.display()
        ));
        let nothing_found = |_: &str, _| Vec::new();
        let gate = Gate::with_lookup(Reach::Public, Vec::new(), nothing_found);
        job.gate = internet.then_some(gate);

        let finished = agent.finish(job).await;

        let lines: Vec<_> = finished.output.lines().collect();
        let proxy = lines.last().unwrap();
        let options = match (stealth, internet) {
            (false, _) => format!(" --proxy {proxy}"),
            (true, true) => format!(" --proxy {proxy} --stealth"),
            (true, false) => " --stealth".to_owned(),
        };
        assert_eq!(
            proxy.starts_with("http://127.0.0.1:"),
            internet,
            "{lines:?}"
        );
        let started = format!("/opt/obscura/obscura{options} fetch http://a.example/ b");
        assert_eq!(
            lines[..4],
            [
                &*started,
                "obscura",
                "obscura-worker",
                "/opt/obscura/obscura-worker "
            ]
        );
        assert!(lines[4].contains("Read-only file system"), "{lines:?}");
        assert!(lines[5].contains("No such file or directory"), "{lines:?}");
    }
}

/// Programs that run without any trouble with the system calls that are closed.
#[tokio::test]
async fn the_usual_programs_work() {
    let threads = "python3 -c '
from concurrent.futures import ThreadPoolExecutor
import socket, subprocess
def work(n):
    one, other = socket.socketpair()
    one.send(subprocess.check_output([\"echo\", str(n)]))
    return int(other.recv(10))
print(sum(ThreadPoolExecutor(8).map(work, range(20))))'";
    let git = "git init -q x && cd x && touch file && git add file
         git -c user.name=a -c user.email=a@b.example commit -qm one && git log --format=%s";
    let node = r#"node -e '
const http = require("http");
const { Worker } = require("worker_threads");
require("fs").promises.writeFile("page", "page").then(() => {
    const read = (_, answer) => require("fs").createReadStream("page").pipe(answer);
    const server = http.createServer(read).listen(0, "127.0.0.1", async () => {
        const page = await fetch(`http://127.0.0.1:${server.address().port}`);
        const text = await page.text();
        const code = "require(\"worker_threads\").parentPort.postMessage(\"thread\")";
        new Worker(code, { eval: true }).on("message", (thread) => {
            const child = require("child_process").execSync("echo child");
            console.log(text, thread, child.toString().trim());
            process.exit();
        });
    });
});'"#;
    for (command, output) in [
        (threads, "190\n"),
        (git, "one\n"),
        (node, "page thread child\n"),
    ] {
        // Not every computer has it.
        if command == node && !Path::new("/usr/bin/node").exists() {
            continue;
        }
        let finished = Agent::new().run(command).await;

        assert_eq!(finished.output, output, "{command}");
        assert_eq!(finished.exit_code, Some(0), "{command}");
    }
}

/// That of Debian and Ubuntu has its settings in `/etc`.
#[tokio::test]
async fn the_matplotlib_of_the_system_draws() {
    if !Path::new("/usr/lib/python3/dist-packages/matplotlib").exists() {
        println!("this computer has no Matplotlib, so nothing was tested");
        return;
    }
    let agent = Agent::new();
    let command = "/usr/bin/python3 -c '
from matplotlib import pyplot
pyplot.plot([1, 3, 2])
pyplot.savefig(\"chart.png\")'";

    let finished = agent.run(command).await;

    assert_eq!(finished.exit_code, Some(0), "{}", finished.output);
    let chart = fs::read(agent.work_dir.join("chart.png")).unwrap();
    assert!(chart.starts_with(b"\x89PNG"), "{}", chart.len());
}

/// Without the variable for that, Node warns of its own support for a proxy each time.
#[tokio::test]
async fn node_adds_nothing_to_the_output() {
    if !Path::new("/usr/bin/node").exists() {
        println!("this computer has no Node, so nothing was tested");
        return;
    }
    let agent = Agent::new();
    let run = async |command: &str| {
        let mut job = agent.job(command);
        // Without internet there is no proxy.
        job.gate = Some(Gate::with_lookup(Reach::Public, Vec::new(), |_, _| {
            Vec::new()
        }));
        agent.finish(job).await.output
    };

    assert_eq!(
        run("node -e 'console.log(process.env.NODE_USE_ENV_PROXY)'").await,
        "1\n"
    );
    // An agent that looks for a mistake can have the warnings all the same.
    let warn = "unset NODE_NO_WARNINGS; node -e 'process.emitWarning(\"it is old\")'";
    let output = run(warn).await;
    assert!(output.contains("Warning: it is old"), "{output}");
}

// Whether it has started

/// The program has the same output as the parts of the app before it, and it can also
/// read from there. The app is slow here, so that the program is always faster.
#[tokio::test]
async fn a_command_cannot_hide_that_it_ran() {
    let command = "python3 -c '
import os
output = os.open(\"/proc/self/fd/1\", os.O_RDONLY | os.O_NONBLOCK)
try:
    print(os.read(output, 1000), file=open(\"taken\", \"w\"))
except BlockingIOError:
    pass'
         ls -l /proc/1/fd /proc/$$/fd | grep -c socket
         echo done";
    for _ in 0..3 {
        let agent = Agent::new();
        // This is the only thread of the app.
        let busy = async {
            loop {
                std::thread::sleep(Duration::from_millis(100));
                sleep(Duration::from_millis(1)).await;
            }
        };

        let finished = tokio::select! {
            finished = agent.run(command) => finished,
            () = busy => unreachable!(),
        };

        assert_eq!(finished.output, "0\ndone\n");
        let taken = fs::read_to_string(agent.work_dir.join("taken"));
        assert!(taken.is_err(), "{taken:?}");
    }
}

#[tokio::test]
async fn a_start_that_fails_with_much_output_is_reported_soon() {
    let mut agent = Agent::new();
    let program = agent.root.join("program");
    // From another process: one that is open for writing here could not be run.
    let written = Command::new("sh")
        .args([
            "-c",
            "printf '#!/bin/sh\nseq 3000000\nexit 1\n' > $0; chmod +x $0",
        ])
        .arg(&program)
        .status();
    assert!(written.await.unwrap().success());
    agent.config.self_bin = program;
    let start = Instant::now();

    let refusal = agent.refusal(agent.job("touch ran")).await;

    assert!(start.elapsed() < Duration::from_secs(5));
    // Not only a command starts like that.
    // In quotes, because a path in it may have been chosen by an agent.
    assert!(refusal.starts_with(r#"the sandbox did not start: "1\n2\n"#));
    assert!(refusal.ends_with(r#"\n3000000""#));
    assert!(refusal.len() < 35_000, "{}", refusal.len());
}

#[tokio::test]
async fn a_working_folder_that_cannot_be_entered_is_refused() {
    let agent = Agent::new();
    let set_mode = |mode| fs::set_permissions(&agent.work_dir, Permissions::from_mode(mode));
    set_mode(0o000).unwrap();

    let refusal = agent.refusal(agent.job("touch ~/ran")).await;

    set_mode(0o700).unwrap();
    let expected = format!("cannot enter {}", agent.work_dir.display());
    assert!(refusal.contains(&expected), "{refusal}");
    assert!(!agent.home().join("ran").exists());
}

// Its end

/// Processes that try to stay, each with `marker` in its arguments. The last one
/// makes the file `ready`.
fn staying(marker: &str) -> String {
    let forever = format!("bash -c 'trap \"\" TERM HUP; while :; do sleep 1; done' {marker}");
    format!(
        "setsid {forever} &
         nohup {forever} > /dev/null 2>&1 &
         ({forever} & disown)
         python3 -c '
import os, time
if os.fork() == 0:
    os.setsid()
    if os.fork() == 0:
        open(\"ready\", \"w\").close()
        while True: time.sleep(1)
    os._exit(0)
os.wait()' {marker}
         until [ -e ready ]; do sleep 0.01; done\n"
    )
}

#[tokio::test]
async fn what_is_left_behind_does_not_delay_the_result() {
    let agent = Agent::new();
    let marker = marker();
    let start = Instant::now();

    // They hold the output open.
    let finished = agent.run(&(staying(&marker) + "sleep 60 & echo ok")).await;

    assert!(start.elapsed() < END, "{:?}", start.elapsed());
    assert_eq!((&*finished.output, finished.exit_code), ("ok\n", Some(0)));
    assert_none_left(&marker).await;
}

#[tokio::test]
async fn stop_and_drop_leave_nothing() {
    for dropped in [false, true] {
        let agent = Agent::new();
        let marker = marker();
        // The end of a program with much memory takes a while. It does not hold the
        // output open, which would be another reason to wait for it.
        let large = "python3 -c '
import time
memory = bytearray(b\"x\") * (400 << 20)
open(\"large\", \"w\").close()
time.sleep(60)' > /dev/null 2>&1";
        let command = "echo begun\n".to_owned() + &staying(&marker) + large;
        let stop = CancellationToken::new();
        let mut running = Box::pin(run(&agent.config, agent.job(&command), &stop));
        tokio::select! {
            finished = &mut running => panic!("{finished:?}"),
            () = agent.wait_for("large") => {}
        }
        assert!(processes(&marker).len() >= 4);
        let scope = scope(&marker);

        if dropped {
            drop(running);
        } else {
            stop.cancel();
            let stopped = timeout(END, running).await.unwrap().unwrap();
            assert!(stopped.stopped, "{stopped:?}");
            assert_eq!((stopped.exit_code, stopped.limit), (None, None));
            assert_eq!(stopped.output, "begun\n");
            assert!(!stopped.duration.is_zero());
            // Not only soon after.
            let events = fs::read_to_string(scope.join("cgroup.events"));
            assert!(!events.is_ok_and(|events| events.contains("populated 1")));
        }

        assert_none_left(&marker).await;
        assert_goes("the scope", || scope.exists()).await;
        let runs = &agent.config.runtime_dir;
        assert_goes("the folder", || fs::read_dir(runs).unwrap().count() > 0).await;
    }
}

/// Its name was already told to the name service, so the operator has to see it.
#[tokio::test]
async fn a_site_is_named_if_the_command_ends_while_it_is_looked_up() {
    let agent = Agent::new();
    let mut job = agent.job(
        "exec 3<> /dev/tcp/127.0.0.1/3128
         printf 'CONNECT shop.example:443 HTTP/1.1\\r\\n\\r\\n' >&3
         until [ -e asked ]; do sleep 0.01; done",
    );
    let asked = agent.work_dir.join("asked");
    let lookup = move |_: &str, _| {
        fs::write(&asked, "").unwrap();
        Vec::new()
    };
    let gate = Gate::with_lookup(Reach::Public, Vec::new(), lookup);
    job.gate = Some(gate.answering_after(10 * PATIENCE));

    let finished = agent.finish(job).await;

    assert_eq!(finished.exit_code, Some(0), "{finished:?}");
    let visit = Visit {
        target: "shop.example".to_owned(),
        refused: Some("no answer before the end".to_owned()),
    };
    assert_eq!(finished.visits, [visit]);
}

/// The tool for pages has tests of its own.
#[tokio::test]
async fn a_page_needs_neither_the_home_of_the_agent_nor_a_disk() {
    let agent = Agent::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = listener.local_addr().unwrap();
    let mut job = agent.job("");
    job.program = Program::Page {
        url: "http://shop.example/ssd".to_owned(),
        start: 4,
        browser: false,
    };
    job.folders.clear();
    let gate = Gate::with_lookup(Reach::Public, Vec::new(), move |_, _| vec![(server, true)]);
    job.gate = Some(gate);
    // For a command, no disk would be large enough.
    job.limits.free_space = u64::MAX;

    let serving = async {
        let (client, _) = listener.accept().await.unwrap();
        let mut client = BufReader::new(client);
        let mut request = String::new();
        // As every site does: the reader may be slower than an answer to nothing.
        while !request.ends_with("\r\n\r\n") {
            assert_ne!(client.read_line(&mut request).await.unwrap(), 0);
        }
        let answer = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nabout disks";
        client.write_all(answer).await.unwrap();
        client.shutdown().await.unwrap();
    };
    let (finished, ()) = tokio::join!(agent.finish(job), serving);

    assert_eq!(finished.exit_code, Some(0), "{finished:?}");
    let expected = "Address: http://shop.example/ssd\n\nt disks";
    assert_eq!(finished.output, expected);
    assert!(!agent.home().exists());
}

#[tokio::test]
async fn a_command_that_was_stopped_before_does_not_run() {
    let agent = Agent::new();
    let stop = CancellationToken::new();
    stop.cancel();

    let finished = run(&agent.config, agent.job("touch ran"), &stop).await;

    let finished = finished.unwrap();
    assert!(finished.stopped && finished.output.is_empty());
    assert!(!agent.work_dir.join("ran").exists());
}

/// Not a test, but the process that `the_end_of_the_app_leaves_nothing` kills.
#[tokio::test]
#[ignore = "only for use by other tests"]
async fn app() {
    let Some(folder) = std::env::var_os("APP_FOLDER") else {
        return;
    };
    let agent = Agent::of(Path::new(&folder), ID);
    agent.run(&std::env::var("APP_COMMAND").unwrap()).await;
}

#[tokio::test]
async fn the_end_of_the_app_leaves_nothing() {
    let agent = Agent::new();
    let marker = marker();
    let command = staying(&marker) + "while :; do sleep 1; done";
    let mut app = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "app", "--ignored", "--nocapture"])
        .env("APP_FOLDER", &agent.root)
        .env("APP_COMMAND", command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    agent.wait_for("ready").await;
    let scope = scope(&marker);

    // With SIGKILL, so that it can do nothing about it.
    app.kill().await.unwrap();

    assert_none_left(&marker).await;
    assert_goes("the scope", || scope.exists()).await;
}

#[tokio::test]
async fn the_command_is_not_in_the_process_list() {
    let agent = Agent::new();
    let (secret, shown) = (marker(), marker());
    // Next to one that is started with arguments, there is a second Bash with those
    // of the first.
    let mut job = agent.job(&format!(
        "secret={secret}; bash -c 'while :; do sleep 1; done' {shown} &
         (touch ready; until [ -e go ]; do sleep 0.01; done; true)"
    ));
    job.gate = Some(Gate::new(Reach::Sites(Vec::new()), Vec::new()));

    let (_, unit) = tokio::join!(agent.finish(job), async {
        agent.wait_for("ready").await;
        while processes(&shown).is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
        let found = processes(&secret);
        assert!(found.is_empty(), "{found:?}");
        let account = fs::metadata(&agent.root).unwrap().uid();
        let unit = Command::new("systemctl")
            .args(["--user", "show"])
            .arg(scope(&shown).file_name().unwrap())
            .env("XDG_RUNTIME_DIR", format!("/run/user/{account}"))
            .output()
            .await
            .unwrap();
        fs::write(agent.work_dir.join("go"), "").unwrap();
        String::from_utf8(unit.stdout).unwrap()
    });

    assert!(!unit.contains(&secret), "{unit}");
    for property in [
        // The journal keeps this for long, and the names of folders are not for it.
        "Description=A command of an agent",
        "MemoryMax=536870912",
        "MemorySwapMax=0",
        "TasksMax=100",
        "CPUWeight=20",
        "OOMPolicy=continue",
        // 30 seconds more than the command has, and then for certain.
        "RuntimeMaxUSec=1min",
        "KillSignal=9",
    ] {
        assert!(
            unit.lines().any(|line| line == property),
            "{property}: {unit}"
        );
    }
}

// The check at the start

#[tokio::test]
async fn the_check_passes_and_leaves_nothing() {
    let agent = Agent::new();

    assert_eq!(commands::check(&agent.config).await, Ok(()));

    let left = fs::read_dir(&agent.config.runtime_dir).unwrap().count();
    assert_eq!(left, 0);
    // It is not a command of an agent.
    let homes = fs::read_dir(agent.config.data_dir.join("agents"));
    assert_eq!(homes.unwrap_err().kind(), ErrorKind::NotFound);
}

#[tokio::test]
async fn the_check_says_what_does_not_work() {
    let mut agent = Agent::new();
    agent.config.self_bin = agent.root.join("missing");

    let reason = commands::check(&agent.config).await.unwrap_err();

    let start = "Commands do not work on this computer: ";
    assert!(reason.starts_with(start), "{reason}");
    assert!(reason.contains("missing"), "{reason}");
}
