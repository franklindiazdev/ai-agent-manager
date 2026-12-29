//! Runs one program of an agent in the second sandbox: without the token, with the
//! folders of the agent, with limits, and with the proxy as its only way out.
//!
//! The program is not trusted, and neither is anything that it can write to. The
//! app reads only its output, and what the watcher outside the sandbox says.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, Permissions, TryLockError};
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::io::AsyncReadExt;
use tokio::net::{UnixListener, UnixStream};
use tokio::process::ChildStdout;
use tokio::sync::Semaphore;
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_util::sync::CancellationToken;

use crate::access::Checked;
use crate::api::App;
use crate::config::Config;
use crate::documents::{Converter, Format};
use crate::events::Event;
use crate::run_folder::{self, CHANNEL, RunFolder};
use crate::sandbox::watch::{AT_MEMORY_LIMIT, OUT_OF_MEMORY};
use crate::sandbox::{
    self, AGENT_SOCKET, Gate, PROXY_SOCKET, Sandbox, Visit, keep_open, serve_proxy,
};
use crate::ssh::{Agent, Use, serve_agent};
use crate::words::quoted;

mod limits;
mod output;
mod size;
mod space;

pub use limits::{Limit, Limits};
pub(crate) use limits::{MAX_READER_MEMORY, has_room_for};
pub use output::LeftOut;
pub use space::{Browsers, Chrome, chrome};

use limits::{START_TIME, Scope, Space, start_time};
use output::Output;

/// How long to wait for the rest of the output once everything has ended. Longer
/// means that something outside holds it open.
const REST_TIME: Duration = Duration::from_secs(1);
/// The most that is read of what the watcher and systemd-run say.
const MAX_REPORT_BYTES: u64 = 64 * 1024;
const READ_BYTES: usize = 64 * 1024;

/// The time before the first repetition of a check that has failed. It grows up to the
/// last one.
const FIRST_PAUSE: Duration = Duration::from_secs(5);
const LAST_PAUSE: Duration = Duration::from_secs(60);

pub enum Program {
    /// A command for Bash.
    Shell(String),
    /// Reads a page of the web, see `pages`. With exit code 0, the output is the
    /// answer, and otherwise a sentence that says why there is none. A page can have
    /// harmed the program, so neither is to be trusted.
    Page {
        url: String,
        /// The first character of its text to give.
        start: usize,
        /// Whether to open it in one of `Browsers`.
        browser: bool,
    },
    /// Turns a document into text, see `documents`. It is like a page, but it has no use
    /// for a gate.
    Document {
        /// Read from where it is now.
        document: File,
        format: Format,
        converter: Converter,
    },
}

/// One program of an agent.
pub struct Job {
    pub agent_id: String,
    pub program: Program,
    /// The first one is where a command starts. A page or a document needs none.
    pub folders: Vec<Checked>,
    /// The folder of a `files::View`, which is read-only in the sandbox.
    pub view: Option<PathBuf>,
    /// Without one, there is no network.
    pub gate: Option<Gate>,
    /// Lets a command log in over SSH with the key of its agent. A page or a document gets
    /// none.
    pub ssh: Option<Agent>,
    /// Counts from the start of the program.
    pub time_limit: Duration,
    pub limits: Limits,
}

/// How a program ended.
#[derive(Debug, Default)]
pub struct Finished {
    /// `None` if it did not end by itself.
    pub exit_code: Option<i32>,
    pub limit: Option<Limit>,
    /// Whether memory ran out on the computer, and not at the limit of the program. Then
    /// `limit` is `Memory` as well.
    pub computer_was_full: bool,
    /// Whether `stop` ended it. If that was before it started, all the rest is empty.
    pub stopped: bool,
    /// What it printed, with errors, in the order in which it came. The middle is
    /// left out if it is long.
    pub output: String,
    pub left_out: Option<LeftOut>,
    /// What it asked the proxy for.
    pub visits: Vec<Visit>,
    /// What it did with the key of its agent.
    pub ssh: Vec<Use>,
    pub duration: Duration,
}

impl Finished {
    /// Of a program that was stopped before it started.
    fn stopped() -> Finished {
        Finished {
            stopped: true,
            ..Finished::default()
        }
    }
}

/// Runs a program to its end, or until `stop`. `Err` only if it could not start. When
/// this returns, nothing of it runs any more.
///
/// Dropping the future ends everything, too, but only a moment later.
pub async fn run(
    config: &Config,
    mut job: Job,
    stop: &CancellationToken,
) -> anyhow::Result<Finished> {
    let home = match job.program {
        Program::Shell(_) => Some(home(config, &job.agent_id)),
        // Strangers decide what is in these. They never see the home of the agent or use its
        // key, and they write to no disk, see `space::set_up`.
        Program::Page { .. } | Program::Document { .. } => {
            job.ssh = None;
            (job.limits.free_space, job.limits.free_files) = (0, 0);
            job.limits.memory = job.limits.memory.min(MAX_READER_MEMORY);
            None
        }
    };
    run_in(config, home, job, stop).await
}

/// How the reason why commands do not work begins.
const NOT_HERE: &str = "Commands do not work on this computer: ";

/// Runs a trivial command as those of agents run. Fails with the reason why that is
/// not possible on this computer, as a sentence for the operator.
pub async fn check(config: &Config) -> Result<(), String> {
    let job = Job {
        agent_id: String::new(),
        // `sandbox-init` has made sure that the filter for system calls holds for
        // itself. This looks whether it also holds for what it starts.
        program: Program::Shell("grep -q '^Seccomp:.2$' /proc/self/status".to_owned()),
        folders: Vec::new(),
        view: None,
        gate: None,
        ssh: None,
        time_limit: START_TIME,
        limits: Limits {
            // That may change while the app runs.
            free_space: 0,
            free_files: 0,
            ..Limits::default()
        },
    };
    let reason = match run_in(config, None, job, &CancellationToken::new()).await {
        Ok(finished) if finished.exit_code == Some(0) => return Ok(()),
        Ok(finished) => problem(&finished),
        Err(error) => format!("{error:#}"),
    };
    Err(format!("{NOT_HERE}{reason}"))
}

/// Why agents cannot run commands on this computer, if so. All copies are the same one,
/// because it can change while the app runs, see [`check_again`].
#[derive(Clone)]
pub struct NoCommands {
    reason: Arc<Mutex<Option<String>>>,
    /// The place for the one document of the whole app that is converted at a time. It is
    /// here because whoever converts one has to look at the reason as well.
    pub(crate) converting: Arc<Semaphore>,
}

impl Default for NoCommands {
    fn default() -> NoCommands {
        NoCommands {
            reason: Arc::default(),
            converting: Arc::new(Semaphore::new(1)),
        }
    }
}

impl NoCommands {
    pub fn because(reason: impl Into<String>) -> NoCommands {
        let no_commands = NoCommands::default();
        *no_commands.lock() = Some(reason.into());
        no_commands
    }

    /// A sentence for the operator, or `None` if commands work.
    pub fn reason(&self) -> Option<String> {
        self.lock().clone()
    }

    /// The same for pages, which need the same sandbox.
    pub fn reason_for_pages(&self) -> Option<String> {
        self.reason_for("Pages")
    }

    /// And for documents.
    pub fn reason_for_documents(&self) -> Option<String> {
        self.reason_for("Documents")
    }

    fn reason_for(&self, what: &str) -> Option<String> {
        let reason = self.reason()?;
        let why = reason.strip_prefix(NOT_HERE).unwrap_or(&reason);
        Some(format!("{what} cannot be read on this computer: {why}"))
    }

    fn lock(&self) -> MutexGuard<'_, Option<String>> {
        self.reason.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// As long as commands do not work, repeats the check that says so, which is [`check`] but
/// for tests. One slow start of systemd must not turn them off until the app is restarted.
/// The log gets one line at the end, and not one for each check. The browsers are told
/// of each change.
pub async fn check_again<F>(app: App, check: impl Fn(Arc<Config>) -> F)
where
    F: Future<Output = Result<(), String>>,
{
    let mut pause = FIRST_PAUSE;
    let mut reason = app.no_commands.reason();
    while reason.is_some() {
        sleep(pause).await;
        pause = LAST_PAUSE.min(3 * pause);
        let now = check(app.config.clone()).await.err();
        if now != reason {
            app.no_commands.lock().clone_from(&now);
            app.events.send(Event::SystemChanged);
            if now.is_none() {
                eprintln!("Commands work on this computer now.");
            }
            reason = now;
        }
    }
}

/// Why the command of `check` has failed, for the operator.
fn problem(finished: &Finished) -> String {
    let said = match finished.output.trim() {
        "" => String::new(),
        output => format!(": {}", quoted(output)),
    };
    match (finished.limit, finished.exit_code) {
        (Some(limit), _) => limit.to_string(),
        (None, Some(code)) => format!("a test command ended with exit code {code}{said}"),
        (None, None) => format!("a test command was ended by something else{said}"),
    }
}

/// What the commands of an agent see as `/home/agent`.
pub fn home(config: &Config, agent_id: &str) -> PathBuf {
    config.agent_dir(agent_id).join("home")
}

/// The space that everything in the home of an agent takes, or what can be counted of it
/// while a command changes it. Not for an async thread, because it may take long. `stop`
/// ends it early, with a wrong answer.
pub fn home_size(config: &Config, agent_id: &str, stop: &CancellationToken) -> anyhow::Result<u64> {
    let home = home(config, agent_id);
    size::measure(&home, u64::MAX, stop)
        .map(|size| size.bytes)
        .with_context(|| format!("cannot measure {}", home.display()))
}

/// Removes the home of an agent with everything in it. The next command gets a new
/// one. Does nothing and returns `false` while a command uses it. Not for an async
/// thread.
pub fn empty_home(config: &Config, agent_id: &str) -> anyhow::Result<bool> {
    let home = home(config, agent_id);
    let failed = || format!("cannot remove {}", home.display());
    let Some(_kept) = keep_out(&home).with_context(failed)? else {
        return Ok(false);
    };
    run_folder::remove(&home).with_context(failed)?;
    Ok(true)
}

/// Whether a command of the agent has not ended yet.
pub(crate) fn is_home_in_use(config: &Config, agent_id: &str) -> anyhow::Result<bool> {
    let home = home(config, agent_id);
    let kept = keep_out(&home).with_context(|| format!("cannot look at {}", home.display()))?;
    Ok(kept.is_none())
}

/// Keeps commands away from a home until what it returns is dropped. Nothing if one uses it.
fn keep_out(home: &Path) -> io::Result<Option<Option<File>>> {
    let agent = match File::open(above(home)) {
        // No command has ever run.
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Some(None)),
        agent => agent?,
    };
    match agent.try_lock() {
        Ok(()) => Ok(Some(Some(agent))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

fn above(home: &Path) -> &Path {
    home.parent().unwrap_or(home)
}

/// Creates the home if need be, and marks it as in use for as long as the file that
/// it returns is open. That is the folder above, which no command sees and could
/// keep locked. Waits while `empty_home` removes the old one.
fn use_home(home: &Path) -> io::Result<File> {
    let above = above(home);
    let mut private = DirBuilder::new();
    let private = private.recursive(true).mode(0o700);
    private.create(above)?;
    let in_use = File::open(above)?;
    in_use.lock_shared()?;
    private.create(home)?;
    // The agent may have changed it.
    fs::set_permissions(home, Permissions::from_mode(0o700))?;
    Ok(in_use)
}

/// `run` with this home, or with one that is new and goes with the run.
async fn run_in(
    config: &Config,
    home: Option<PathBuf>,
    job: Job,
    stop: &CancellationToken,
) -> anyhow::Result<Finished> {
    if stop.is_cancelled() {
        return Ok(Finished::stopped());
    }
    // The longest path of a socket that a program can have. It counts for all of them, or
    // the commands of an agent would stop working once it has a key.
    let socket = Path::new(CHANNEL).join(AGENT_SOCKET);
    let folder = RunFolder::create(config, &socket)?;
    let home = home.unwrap_or_else(|| folder.path().join("home"));
    let self_bin = std::path::absolute(&config.self_bin)?;
    let config = config.clone();
    let stop = stop.child_token();
    let _stops_when_dropped = stop.clone().drop_guard();
    // Not on an async thread, because the home may be large, and a folder may be on
    // another computer.
    let preparing_stop = stop.clone();
    let mut preparing = spawn_blocking(move || {
        let browsers = Browsers::find(&config);
        Prepared::new(folder, &home, &self_bin, &browsers, job, &preparing_stop)
    });
    let prepared = tokio::select! {
        biased;
        () = stop.cancelled() => {
            // The home is in use until then.
            let _ = timeout(REST_TIME, preparing).await;
            return Ok(Finished::stopped());
        }
        prepared = &mut preparing => prepared??,
    };

    // In a task of its own, which cleans up even if nobody waits any more.
    let running = tokio::spawn(async move { prepared.run(&stop).await });
    // It is never cancelled, so the only error is a panic.
    running
        .await
        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
}

/// Everything that a program needs before it starts.
struct Prepared {
    folder: RunFolder,
    /// See `use_home`.
    _in_use: File,
    space: Space,
    /// Bubblewrap and its arguments.
    arguments: Vec<OsString>,
    start_time: Duration,
    self_bin: PathBuf,
    job: Job,
}

impl Prepared {
    fn new(
        folder: RunFolder,
        home: &Path,
        self_bin: &Path,
        browsers: &Browsers,
        job: Job,
        stop: &CancellationToken,
    ) -> anyhow::Result<Prepared> {
        let in_use = use_home(home).with_context(|| format!("cannot create {}", home.display()))?;
        let space = Space::new(home, &job.folders, &job.limits, stop)?;
        if !space.has_free(&job.limits) {
            bail!(Limit::Disk);
        }
        let arguments = space::set_up(folder.path(), home, self_bin, browsers, &job)?;
        Ok(Prepared {
            start_time: start_time(&arguments),
            arguments,
            folder,
            _in_use: in_use,
            space,
            self_bin: self_bin.to_owned(),
            job,
        })
    }

    async fn run(mut self, stop: &CancellationToken) -> anyhow::Result<Finished> {
        // What is in a set ends with it.
        let mut proxy = JoinSet::new();
        let gate = self.job.gate.take().map(Arc::new);
        if let Some(gate) = &gate {
            proxy.spawn(serve_proxy(self.listen(PROXY_SOCKET)?, gate.clone()));
        }
        let mut ssh_server = JoinSet::new();
        let ssh = self.job.ssh.take().map(Arc::new);
        if let Some(agent) = &ssh {
            ssh_server.spawn(serve_agent(self.listen(AGENT_SOCKET)?, agent.clone()));
        }
        let mut running = Running::start(&self)?;
        let end = running.follow(&self, stop).await;
        let ended = Instant::now();
        // Before all that can take long. The command can have handed an open connection to
        // somebody who is still there. Nobody uses the key after its end, or a login that was
        // made with it, which goes through the proxy.
        running.kill();
        ssh_server.shutdown().await;
        proxy.shutdown().await;
        let ssh = ssh.map(|agent| agent.close()).unwrap_or_default();
        let report = running.end().await;
        self.folder.remove().await;

        let (output, left_out) = std::mem::take(&mut running.printed.output).into_text();
        // Not before everything has ended: only then nothing can start any more.
        let Some(began) = running.mark.seen else {
            match end {
                End::Stopped => return Ok(Finished::stopped()),
                End::At(Limit::Time(_)) => bail!(
                    "the sandbox did not start within {} seconds",
                    self.start_time.as_secs()
                ),
                End::At(limit) => bail!(limit),
                End::Itself(_) => {
                    // It may name a folder, as an agent has called it.
                    let said = [output.trim(), report.text.trim()].join("\n");
                    bail!("the sandbox did not start: {}", quoted(said.trim()));
                }
            }
        };
        let stopped = matches!(end, End::Stopped);
        let time_is_up = began + self.job.time_limit;
        let (exit_code, limit) = match end {
            End::Stopped => (None, None),
            End::At(Limit::Time(_)) if self.space.has_grown_unseen(time_is_up, stop).await => {
                (None, Some(Limit::Home))
            }
            End::At(limit) => (None, Some(limit)),
            End::Itself(code) if report.out_of_memory => (code, Some(Limit::Memory)),
            // As Bash reports the signal that comes at this limit.
            End::Itself(Some(code)) if code == 128 + libc::SIGXFSZ => {
                (Some(code), Some(Limit::FileSize))
            }
            End::Itself(code) => {
                let is_too_large = self.space.has_grown_unseen(time_is_up, stop).await;
                (code, is_too_large.then_some(Limit::Home))
            }
        };
        Ok(Finished {
            exit_code,
            limit,
            computer_was_full: report.out_of_memory && !report.at_memory_limit,
            stopped,
            output,
            left_out,
            visits: gate.map(|gate| gate.visits()).unwrap_or_default(),
            ssh,
            duration: ended.saturating_duration_since(began),
        })
    }

    /// Makes a socket in the channel folder.
    fn listen(&self, name: &str) -> anyhow::Result<UnixListener> {
        let socket = self.folder.path().join(CHANNEL).join(name);
        UnixListener::bind(&socket)
            .with_context(|| format!("cannot listen on {}", socket.display()))
    }
}

enum End {
    /// With the exit code, which the watcher passes on.
    Itself(Option<i32>),
    At(Limit),
    Stopped,
}

/// A sandbox in its scope. Dropping it ends everything in it.
struct Running {
    sandbox: Sandbox,
    scope: Scope,
    mark: Mark,
    printed: Printed,
}

impl Running {
    fn start(prepared: &Prepared) -> anyhow::Result<Running> {
        let Job {
            limits, time_limit, ..
        } = &prepared.job;
        let scope = Scope::new();
        let mut command = scope.command(limits, *time_limit, prepared.start_time)?;
        // `other` goes to the sandbox. Here it is closed after the start.
        let (mark, other) = net::UnixStream::pair()?;
        let number = other.as_raw_fd();
        let input = match &prepared.job.program {
            // Bubblewrap reads it and closes it, see `space::set_up`.
            Program::Document { document, .. } => document.try_clone()?.into(),
            _ => Stdio::null(),
        };
        command
            .arg(&prepared.self_bin)
            .args(["sandbox-watch", "--in-scope", &number.to_string()])
            .args(&prepared.arguments)
            // The last argument for `sandbox-init run`.
            .arg(number.to_string())
            .stdin(input)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: only makes a system call, which is allowed after a fork.
        unsafe { command.pre_exec(move || keep_open(number)) };
        let mark = Mark::new(mark)?;
        let mut sandbox = sandbox::start(command).context("cannot run systemd-run")?;
        let pipe = sandbox.stdout.take().context("a sandbox without output")?;
        Ok(Running {
            sandbox,
            scope,
            mark,
            printed: Printed::new(pipe, &prepared.job.program),
        })
    }

    /// Reads the output until the program ends, or until there is a reason to end it.
    async fn follow(&mut self, prepared: &Prepared, stop: &CancellationToken) -> End {
        let Prepared { space, job, .. } = prepared;
        let started = Instant::now();
        let mut used_up = pin!(space.used_up(&job.limits));
        loop {
            let deadline = match self.mark.seen {
                Some(began) => began + job.time_limit,
                None => started + prepared.start_time,
            };
            tokio::select! {
                // A program that prints without end must not put off its own end.
                biased;
                () = stop.cancelled() => return End::Stopped,
                // Before the deadline, which may have passed while the computer slept.
                () = self.mark.look(), if self.mark.may_come => {
                    // Its scope is there, too.
                    self.scope.find(self.sandbox.id());
                }
                () = sleep_until(deadline) => return End::At(Limit::Time(job.time_limit)),
                limit = &mut used_up => return End::At(limit),
                () = self.printed.read(), if self.printed.may_come => {}
                status = self.sandbox.wait() => {
                    return End::Itself(status.ok().and_then(|status| status.code()));
                }
            }
        }
    }

    /// Ends everything that still runs, waits for that, and reads what is left to
    /// read.
    async fn end(&mut self) -> Report {
        self.kill();
        let _ = timeout(REST_TIME, self.sandbox.wait()).await;
        self.scope.is_over().await;
        let mark = async {
            while self.mark.may_come {
                self.mark.look().await;
            }
        };
        let _ = timeout(REST_TIME, mark).await;
        let rest = async {
            while self.printed.may_come {
                self.printed.read().await;
            }
        };
        let _ = timeout(REST_TIME, rest).await;
        let mut said = Vec::new();
        if let Some(errors) = &mut self.sandbox.stderr {
            let mut errors = errors.take(MAX_REPORT_BYTES);
            let _ = timeout(REST_TIME, errors.read_to_end(&mut said)).await;
        }
        Report::parse(&String::from_utf8_lossy(&said))
    }

    fn kill(&mut self) {
        // While the watcher is there, because through it the scope is found.
        self.scope.find(self.sandbox.id());
        self.sandbox.kill();
        self.scope.kill();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Tells that the program is about to start, see `sandbox::inside::run_command`. Has a
/// way of its own, because the program can also read what is in its output.
struct Mark {
    socket: UnixStream,
    may_come: bool,
    /// When it came.
    seen: Option<Instant>,
}

impl Mark {
    fn new(socket: net::UnixStream) -> io::Result<Mark> {
        socket.set_nonblocking(true)?;
        Ok(Mark {
            socket: UnixStream::from_std(socket)?,
            may_come: true,
            seen: None,
        })
    }

    /// Waits for it, or until it cannot come any more. May be cancelled.
    async fn look(&mut self) {
        let read = self.socket.read(&mut [0]).await;
        if let Ok(1) = read {
            self.seen = Some(Instant::now());
        }
        self.may_come = false;
    }
}

/// The output of a sandbox: of the program, or before it of the parts around it, if
/// they cannot start it.
struct Printed {
    pipe: ChildStdout,
    may_come: bool,
    buffer: Vec<u8>,
    output: Output,
}

impl Printed {
    fn new(pipe: ChildStdout, program: &Program) -> Printed {
        Printed {
            pipe,
            may_come: true,
            buffer: vec![0; READ_BYTES],
            output: match program {
                Program::Shell(_) => Output::default(),
                Program::Page { .. } => Output::for_page(),
                Program::Document { .. } => Output::for_document(),
            },
        }
    }

    /// Reads the next part, or finds that there is none. May be cancelled.
    async fn read(&mut self) {
        let bytes = self.pipe.read(&mut self.buffer).await.unwrap_or(0);
        self.output.push(&self.buffer[..bytes]);
        self.may_come = bytes > 0;
    }
}

/// What the watcher and systemd-run said. Nothing in the sandbox can write there.
struct Report {
    out_of_memory: bool,
    /// Whether that was at the limit of the scope.
    at_memory_limit: bool,
    text: String,
}

impl Report {
    fn parse(said: &str) -> Report {
        let (counts, text): (Vec<&str>, Vec<&str>) = said
            .lines()
            .partition(|line| line.starts_with(OUT_OF_MEMORY) || line.starts_with(AT_MEMORY_LIMIT));
        let has_any = |name| {
            let mut counts = counts.iter().filter_map(|line| line.strip_prefix(name));
            counts.any(|count| count != "0")
        };
        Report {
            out_of_memory: has_any(OUT_OF_MEMORY),
            at_memory_limit: has_any(AT_MEMORY_LIMIT),
            text: text.join("\n"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_tells_whose_memory_ran_out() {
        for (said, expected) in [
            ("oom_kill 0\noom 0\n", (false, false)),
            ("oom_kill 2\noom 1\n", (true, true)),
            // For another program.
            ("oom_kill 1\noom 0\n", (true, false)),
            ("cannot run /usr/bin/bwrap\n", (false, false)),
        ] {
            let report = Report::parse(said);

            assert_eq!((report.out_of_memory, report.at_memory_limit), expected);
            assert_eq!(report.text.is_empty(), said.starts_with("oom"));
        }
    }

    #[test]
    fn a_check_that_has_failed_says_so_in_words() {
        let ended = |exit_code, output: &str| Finished {
            exit_code,
            output: output.to_owned(),
            duration: Duration::from_millis(12),
            ..Finished::default()
        };
        let at_a_limit = Finished {
            limit: Some(Limit::Time(Duration::from_secs(10))),
            ..Finished::default()
        };
        for (finished, expected) in [
            (ended(Some(1), ""), "a test command ended with exit code 1"),
            (
                ended(Some(2), "grep: /proc: no \"such\"\nfile\n"),
                r#"a test command ended with exit code 2: "grep: /proc: no \"such\"\nfile""#,
            ),
            (
                ended(None, ""),
                "a test command was ended by something else",
            ),
            (
                at_a_limit,
                "The command was ended because its time (10 seconds) was up.",
            ),
        ] {
            assert_eq!(problem(&finished), expected);
        }
    }
}
