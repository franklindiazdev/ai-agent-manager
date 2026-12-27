//! Runs a program in a Bubblewrap sandbox that sees only its own folders, and
//! whose only way out is the proxy.
//!
//! The program is not trusted: it may be an agent that was fooled by text that
//! it read.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, PipeWriter};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

mod addresses;
mod filter;
mod gate;
pub mod inside;
mod proxy;
pub mod watch;

pub use addresses::is_public;
pub use gate::{Gate, MAX_VISITS, Reach, Visit};
pub(crate) use proxy::REFUSAL_MARK;
pub use proxy::serve_proxy;

/// The only places that Claude Code may reach, for [`Reach::Exactly`].
pub const ALLOWED: &[&str] = &["api.anthropic.com:443"];
/// The name of the proxy's socket in the channel folder.
pub const PROXY_SOCKET: &str = "proxy.sock";
/// The same for the SSH agent of a command.
pub const AGENT_SOCKET: &str = "ssh-agent.sock";
/// Where programs in the sandbox find the proxy.
pub(crate) const PROXY_ADDRESS: &str = "127.0.0.1:3128";
/// The channel folder, as seen from inside.
pub(crate) const CHANNEL_DIR: &str = "/run/manager";

const ISOLATION: &[&str] = &[
    "--unshare-all",
    "--die-with-parent",
    "--ro-bind",
    "/usr",
    "/usr",
    "--symlink",
    "usr/bin",
    "/bin",
    "--symlink",
    "usr/lib",
    "/lib",
    "--symlink",
    "usr/lib64",
    "/lib64",
    "--proc",
    "/proc",
    "--dev",
    "/dev",
    "--dir",
    "/home/agent",
];
/// The list of keys has those of the operator.
const KEYS: &str = "/proc/keys";
const CHECK_TIME_LIMIT: Duration = Duration::from_secs(10);
/// Where programs of the system are. Only root can change these folders. The last one is
/// that of NixOS.
const SYSTEM_PROGRAMS: &[&str] = &[
    "/usr/bin",
    "/bin",
    "/usr/local/bin",
    "/usr/sbin",
    "/sbin",
    "/run/current-system/sw/bin",
];

/// The isolation that every sandbox has. Each kind adds its own `/tmp`.
pub(crate) fn isolation() -> Vec<&'static str> {
    isolation_with(Path::new(KEYS).exists())
}

/// Without keys, the kernel has no list of them either. Then there is nothing to cover,
/// and Bubblewrap could not start.
fn isolation_with(keys: bool) -> Vec<&'static str> {
    let cover: &[&str] = if keys {
        &["--ro-bind", "/dev/null", KEYS]
    } else {
        &[]
    };
    [ISOLATION, cover].concat()
}

/// What a sandbox is made of. The folders must exist before the start. The
/// caller creates them with mode 0700.
pub struct SandboxSpec {
    pub claude_bin: PathBuf,
    /// This program. It runs as `sandbox-watch` outside the sandbox, and as
    /// `sandbox-init` and `mcp` inside.
    pub self_bin: PathBuf,
    pub workspace: PathBuf,
    pub claude_dir: PathBuf,
    /// Holds the sockets of the tools and of the proxy.
    pub channel_dir: PathBuf,
    /// The name of a zone in `/usr/share/zoneinfo`. Without one, it is UTC.
    pub time_zone: Option<String>,
}

/// Why a token is refused.
pub const BROKEN_TOKEN: &str =
    "the Claude token has a space, a line break or a control character inside";

/// How Claude Code logs in.
#[derive(Clone, PartialEq)]
pub enum Secret {
    SubscriptionToken(String),
    ApiKey(String),
}

impl Secret {
    /// Reads a token or an API key as the operator gave it, or `None` if it is
    /// empty. The error does not show any of it.
    pub fn parse(text: &str) -> anyhow::Result<Option<Secret>> {
        let text = text.trim();
        // No real one has these. The rest of a token that was broken over two
        // lines would also be missed when error texts are cleaned line by line.
        if text.contains(|c: char| c.is_whitespace() || c.is_control()) {
            bail!(BROKEN_TOKEN);
        }
        Ok(match text {
            "" => None,
            key if key.starts_with("sk-ant-api") => Some(Secret::ApiKey(key.to_owned())),
            token => Some(Secret::SubscriptionToken(token.to_owned())),
        })
    }

    /// The text without the secret.
    pub fn hide_in(&self, text: &str) -> String {
        match self {
            Secret::SubscriptionToken(value) | Secret::ApiKey(value) => {
                text.replace(value, "[hidden]")
            }
        }
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Secret::SubscriptionToken(_) => "SubscriptionToken(hidden)",
            Secret::ApiKey(_) => "ApiKey(hidden)",
        })
    }
}

/// The command that runs Claude Code in a sandbox, to be given to [`start`]. It
/// does not work without that.
///
/// Never log the command: its `Debug` output shows the environment, and with it
/// the secret. The program arguments are visible to every user of the computer.
pub fn command(spec: &SandboxSpec, secret: &Secret, program_args: &[OsString]) -> Command {
    // An update replaces the target of the link, so it is looked up each time.
    // If that fails, Bubblewrap reports the missing file.
    let claude_bin = fs::canonicalize(&spec.claude_bin).unwrap_or_else(|_| spec.claude_bin.clone());

    let mut command = isolated(&spec.self_bin, &system_program("bwrap"));
    command
        .arg("--bind")
        .args([&spec.workspace, Path::new("/work")])
        .arg("--bind")
        .args([&spec.claude_dir, Path::new("/config")])
        .arg("--bind")
        .args([&spec.channel_dir, Path::new(CHANNEL_DIR)])
        .arg("--ro-bind")
        .args([&claude_bin, Path::new("/opt/claude")])
        .arg("--ro-bind")
        .args([&spec.self_bin, Path::new("/opt/ai-agent-manager")])
        .args(["--chdir", "/work"])
        .args(["/opt/ai-agent-manager", "sandbox-init", "--", "/opt/claude"])
        .args(program_args)
        .env("HOME", "/home/agent")
        .env("PATH", "/usr/bin:/bin")
        .env("CLAUDE_CONFIG_DIR", "/config")
        .env("HTTPS_PROXY", format!("http://{PROXY_ADDRESS}"))
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
    if let Some(zone) = &spec.time_zone {
        command.env("TZ", zone);
    }
    // In the environment, because everyone can read the arguments of a process.
    match secret {
        Secret::SubscriptionToken(token) => command.env("CLAUDE_CODE_OAUTH_TOKEN", token),
        Secret::ApiKey(key) => command.env("ANTHROPIC_API_KEY", key),
    };
    command
}

/// Bubblewrap with the isolation and an empty environment, started by the
/// watcher that ends it when the app is gone.
fn isolated(self_bin: &Path, bubblewrap: &Path) -> Command {
    let mut command = Command::new(self_bin);
    command
        .arg("sandbox-watch")
        .arg(bubblewrap)
        .args(isolation())
        .args(["--tmpfs", "/tmp"])
        .env_clear();
    command
}

/// The full path of a program that belongs to the system, such as Bubblewrap.
///
/// Never from the PATH: it can have a folder that an agent may change, now or before,
/// and the program runs outside of every sandbox, in part with the token.
pub(crate) fn system_program(name: &str) -> PathBuf {
    let places = SYSTEM_PROGRAMS.iter().map(|dir| Path::new(dir).join(name));
    let mut found = places.filter(|bin| bin.is_file());
    // If it is not there, the error names this one.
    let usual = || Path::new("/usr/bin").join(name);
    found.next().unwrap_or_else(usual)
}

/// A running sandbox. Dropping it ends everything in it, and so does the end of
/// the app, at every moment from the start on.
pub struct Sandbox {
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
    /// Private, because killing only this process would not be enough.
    watcher: Child,
    /// See [`watch::LIFELINE`].
    _lifeline: PipeWriter,
}

impl Sandbox {
    /// Closes stdin and waits until the program has ended. May be cancelled and
    /// called again.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.stdin = None;
        self.watcher.wait().await
    }

    /// The process id of the watcher. `None` if `wait` has seen its end.
    pub(crate) fn id(&self) -> Option<u32> {
        self.watcher.id()
    }

    /// Ends everything in the sandbox at once. `wait` then returns soon.
    ///
    /// The watcher, both halves of Bubblewrap and `sandbox-init` are in one
    /// process group from the start. The program is not, but it ends with the
    /// inner half, which is the first process of the sandbox.
    pub fn kill(&mut self) {
        // Nothing if it has ended, when the number may belong to another group.
        if let Some(group) = self.watcher.id() {
            // SAFETY: takes no pointers.
            unsafe { libc::kill(-group.cast_signed(), libc::SIGKILL) };
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Starts a sandbox. Like every `spawn` of Tokio, it needs a runtime. Which
/// thread calls it does not matter.
pub fn start(mut command: Command) -> io::Result<Sandbox> {
    let (watched, lifeline) = io::pipe()?;
    let number = watched.as_raw_fd();
    let prepare = move || {
        // A session of its own, and with it a group. It has no terminal, so
        // nothing in the sandbox can type into that of the app. Bubblewrap can do
        // this too, but then its inner half leaves the group before it is set up.
        new_session()?;
        // Only this one process gets the lifeline.
        keep_open(number)
    };
    command.env(watch::LIFELINE, number.to_string());
    // SAFETY: only makes system calls, which are allowed after a fork.
    unsafe { command.pre_exec(prepare) };
    let mut watcher = command.spawn()?;
    Ok(Sandbox {
        stdin: watcher.stdin.take(),
        stdout: watcher.stdout.take(),
        stderr: watcher.stderr.take(),
        watcher,
        _lifeline: lifeline,
    })
}

/// Moves this process to a session and a process group of its own.
fn new_session() -> io::Result<()> {
    // SAFETY: takes no pointers.
    match unsafe { libc::setsid() } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Lets a program that takes the place of this process have an open file. To be called
/// after a fork, so that no other program gets it.
pub(crate) fn keep_open(number: RawFd) -> io::Result<()> {
    // SAFETY: takes no pointers. A number that is not open is an error.
    match unsafe { libc::fcntl(number, libc::F_SETFD, 0) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Closes everything but stdin, stdout and stderr when this process becomes
/// another program. The app closes its own files, but not those that it was
/// itself started with, and an open folder would be a way out of the sandbox.
fn close_on_exec() -> io::Result<()> {
    let (first, last) = (3, libc::c_uint::MAX);
    let how = libc::CLOSE_RANGE_CLOEXEC;
    // SAFETY: takes no pointers. Without the wrapper of libc, which old versions lack.
    match unsafe { libc::syscall(libc::SYS_close_range, first, last, how) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// The exit code of a process that has ended. A signal is reported as shells do.
pub(crate) fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or_default())
}

/// Runs a trivial program with the isolation that agents get. Fails with a
/// message for the operator if that does not work on this computer.
pub async fn check(self_bin: &Path) -> anyhow::Result<()> {
    check_with(self_bin, &system_program("bwrap"), CHECK_TIME_LIMIT).await
}

/// `check` with another Bubblewrap or time limit.
pub async fn check_with(
    self_bin: &Path,
    bubblewrap: &Path,
    time_limit: Duration,
) -> anyhow::Result<()> {
    if let Err(reason) = try_isolation(self_bin, bubblewrap, time_limit).await {
        bail!("Bubblewrap is required and could not start: {reason:#}");
    }
    Ok(())
}

async fn try_isolation(
    self_bin: &Path,
    bubblewrap: &Path,
    time_limit: Duration,
) -> anyhow::Result<()> {
    let mut command = isolated(self_bin, bubblewrap);
    command
        .arg("/usr/bin/true")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut sandbox =
        start(command).with_context(|| format!("cannot run {}", self_bin.display()))?;
    let mut errors = Vec::new();
    let ending = async {
        if let Some(stderr) = &mut sandbox.stderr {
            stderr.read_to_end(&mut errors).await?;
        }
        sandbox.wait().await
    };
    let Ok(status) = tokio::time::timeout(time_limit, ending).await else {
        bail!("no answer after {} seconds", time_limit.as_secs());
    };
    let status = status?;
    if !status.success() {
        match String::from_utf8_lossy(&errors).trim() {
            "" => bail!("it ended with {status}"),
            errors => bail!("{errors}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_of_keys_is_covered_where_there_is_one() {
        let covers = |arguments: Vec<&str>| {
            let mut mounts = arguments.windows(3);
            mounts.any(|mount| mount == ["--ro-bind", "/dev/null", "/proc/keys"])
        };

        assert!(covers(isolation_with(true)));
        assert!(!isolation_with(false).contains(&"/proc/keys"));
        assert_eq!(covers(isolation()), Path::new("/proc/keys").exists());
    }
}
