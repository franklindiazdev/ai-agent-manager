//! The part that runs next to the sandbox, outside it. It starts Bubblewrap and
//! ends the whole sandbox when the app is gone.
//!
//! `--die-with-parent` alone does not do that. The two halves of Bubblewrap ask
//! for that signal at different moments of their start, and an app that dies in
//! between leaves one of them behind. This is outside because Bubblewrap may
//! never get as far as running something inside.
//!
//! The program must not be able to stop this process, or the sandbox would
//! outlive the app. It cannot see this process, and `sandbox-init` starts it in
//! another session, so that its signals do not reach this group either. That
//! does not hold for a program that uses ptrace to control `sandbox-init` or the
//! inner half of Bubblewrap, which are in this group. Systems where
//! `kernel.yama.ptrace_scope` is 0 allow that. A command of an agent also has a
//! scope of systemd, which ends it in that case.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::ptr;
use std::thread;

use anyhow::{Context, ensure};

use super::{close_on_exec, exit_code, filter, keep_open};

/// The variable with the number of the lifeline: the end for reading of a pipe
/// that only the app can write to. It never does. When the app is gone, however
/// that happened, the system closes the pipe.
pub(super) const LIFELINE: &str = "AGENT_MANAGER_LIFELINE";
/// How the names of the scopes of commands begin.
pub(crate) const SCOPE_PREFIX: &str = "ai-agent-manager-";
/// Comes on stderr before the number of processes in a scope that the system has ended
/// because memory ran out.
pub(crate) const OUT_OF_MEMORY: &str = "oom_kill ";
/// And this one before the number of times that it ran out at the limit of the scope. If
/// that is 0, it was that of the computer.
pub(crate) const AT_MEMORY_LIMIT: &str = "oom ";

/// Runs Bubblewrap and returns its exit code. [`super::start`] has made this
/// process the leader of a group, to which both halves of Bubblewrap and
/// `sandbox-init` belong too.
pub fn run(bubblewrap: &OsStr, args: impl Iterator<Item = OsString>) -> anyhow::Result<i32> {
    let status = follow(Command::new(bubblewrap), args, Vec::new(), None)?;
    // Bubblewrap reports a signal to the program as a code. This one was for
    // Bubblewrap itself, and may have left its other half behind.
    if status.signal().is_some() {
        end_group();
    }
    Ok(exit_code(status))
}

/// `run` for a command of an agent, in a scope with limits. Says at the end on
/// stderr whether memory was one that it reached. Only the app can read that:
/// everything in the sandbox gets stdout in place of it.
///
/// `mark` is a file for `sandbox-init`, see [`super::inside::run_command`].
pub fn run_in_scope(
    mark: RawFd,
    bubblewrap: &OsStr,
    args: impl Iterator<Item = OsString>,
) -> anyhow::Result<i32> {
    let scope = scope_of("self").context("this command is only for the app itself")?;
    check_scope(&scope)?;

    let mut command = Command::new(bubblewrap);
    command
        // The program can read the environment of Bubblewrap, too.
        .env_clear()
        .stderr(io::stdout().as_fd().try_clone_to_owned()?);
    let status = follow(command, args, vec![mark], Some(scope.clone()))?;
    let events = fs::read_to_string(scope.join("memory.events")).unwrap_or_default();
    for name in [OUT_OF_MEMORY, AT_MEMORY_LIMIT] {
        let count = events.lines().find_map(|line| line.strip_prefix(name));
        eprintln!("{name}{}", count.unwrap_or("0"));
    }
    if status.signal().is_some() {
        end(Some(&scope));
    }
    Ok(exit_code(status))
}

/// Makes sure that the scope limits a command, and that everything in it can be ended.
fn check_scope(scope: &Path) -> anyhow::Result<()> {
    for limit in ["memory.max", "pids.max"] {
        let value = fs::read_to_string(scope.join(limit)).unwrap_or_default();
        // Where systemd may not set a limit, it says nothing about that.
        ensure!(
            value.trim_end().parse::<u64>().is_ok(),
            "the user services of systemd cannot limit memory and processes here ({limit})"
        );
    }
    // Without it, `kill_scope` does nothing, and a stop would not reach what has left the
    // group.
    ensure!(
        scope.join("cgroup.kill").exists(),
        "Linux is too old to end everything that a command has started: 5.14 or newer is \
         needed (cgroup.kill)"
    );
    Ok(())
}

/// Runs Bubblewrap to its end with these arguments, and with files that stay open. If
/// the app is gone before that, everything ends.
fn follow(
    mut bubblewrap: Command,
    args: impl Iterator<Item = OsString>,
    mut files: Vec<RawFd>,
    scope: Option<PathBuf>,
) -> anyhow::Result<ExitStatus> {
    let lifeline: RawFd = env::var(LIFELINE)
        .ok()
        .and_then(|number| number.parse().ok())
        .context("this command is only for the app itself")?;
    // Bubblewrap must not get the lifeline, nor pass it on.
    close_on_exec()?;
    // SAFETY: opened by `start` for this process, and used nowhere else.
    let mut lifeline = unsafe { File::from_raw_fd(lifeline) };
    thread::Builder::new().spawn(move || {
        let _ = lifeline.read_to_end(&mut Vec::new());
        end(scope.as_deref());
    })?;

    leave_keyring()?;
    let filter = filter::open()?;
    files.push(filter.as_raw_fd());
    bubblewrap
        .args(["--seccomp", &filter.as_raw_fd().to_string()])
        .args(args)
        .env_remove(LIFELINE);
    // SAFETY: only makes system calls, which are allowed after a fork.
    unsafe { bubblewrap.pre_exec(move || files.iter().copied().try_for_each(keep_open)) };
    let status = bubblewrap.status();
    status.with_context(|| format!("cannot run {}", bubblewrap.get_program().display()))
}

/// Gives this thread, and what it starts, a new keyring. The one that it had is that
/// of the session from which the operator has started the app, and all sandboxes would
/// share it.
fn leave_keyring() -> anyhow::Result<()> {
    let join = libc::c_long::from(libc::KEYCTL_JOIN_SESSION_KEYRING);
    // SAFETY: a null pointer in place of a name asks for a new one.
    if unsafe { libc::syscall(libc::SYS_keyctl, join, ptr::null::<libc::c_char>()) } != -1 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if has_no_keys(error.raw_os_error()) {
        return Ok(());
    }
    Err(error).context("cannot make a keyring for the sandbox")
}

/// Whether this error of `keyctl` is no reason not to start: the kernel has no keys, or
/// the container that the app runs in forbids the calls. In a container, the sandbox then
/// still belongs to the old keyring. But the same limit holds for the sandbox, the own
/// filter refuses the calls in any case, and `isolation` covers the list of keys if there
/// is one. After any other error, the calls may work, and only the filter would be left.
fn has_no_keys(error: Option<i32>) -> bool {
    matches!(error, Some(libc::ENOSYS | libc::EPERM))
}

/// Ends the sandbox, and this process with it.
fn end(scope: Option<&Path>) {
    if let Some(scope) = scope {
        // Fails if systemd has removed it meanwhile.
        let _ = kill_scope(scope);
    }
    end_group();
}

fn end_group() {
    // SAFETY: takes no pointers. 0 is the group of this process.
    unsafe { libc::kill(0, libc::SIGKILL) };
}

/// The folder of the scope that a process is in, if it is one of a command.
/// Anything else must never be ended like one: it may be the session of the
/// operator.
pub(crate) fn scope_of(process: &str) -> Option<PathBuf> {
    let group = fs::read_to_string(format!("/proc/{process}/cgroup")).ok()?;
    let path = group.lines().find_map(|line| line.strip_prefix("0::/"))?;
    let name = path.rsplit('/').next()?;
    let is_ours = name.starts_with(SCOPE_PREFIX) && name.ends_with(".scope");
    is_ours.then(|| Path::new("/sys/fs/cgroup").join(path))
}

/// Ends everything in a scope at once, also what has left the group.
pub(crate) fn kill_scope(scope: &Path) -> io::Result<()> {
    fs::write(scope.join("cgroup.kill"), "1")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn a_scope_that_cannot_limit_or_end_a_command_is_not_enough() {
        let scope = TempDir::new().unwrap();
        for file in ["memory.max", "pids.max", "cgroup.kill"] {
            fs::write(scope.path().join(file), "1000\n").unwrap();
        }
        check_scope(scope.path()).unwrap();
        let without = |file: &str, content: Option<&str>| {
            let file = scope.path().join(file);
            let before = fs::read(&file).unwrap();
            match content {
                Some(content) => fs::write(&file, content).unwrap(),
                None => fs::remove_file(&file).unwrap(),
            }
            let error = check_scope(scope.path()).unwrap_err().to_string();
            fs::write(&file, before).unwrap();
            error
        };

        for limit in ["memory.max", "pids.max"] {
            let expected = format!(
                "the user services of systemd cannot limit memory and processes here ({limit})"
            );
            assert_eq!(without(limit, Some("max\n")), expected);
            assert_eq!(without(limit, None), expected);
        }
        assert_eq!(
            without("cgroup.kill", None),
            "Linux is too old to end everything that a command has started: 5.14 or newer is \
             needed (cgroup.kill)"
        );
    }

    #[test]
    fn only_where_nobody_has_keys_the_old_keyring_is_no_problem() {
        for error in [libc::ENOSYS, libc::EPERM] {
            assert!(has_no_keys(Some(error)), "{error}");
        }
        // Too many keys, no memory, no access, and an old one that is not valid.
        for error in [
            libc::EDQUOT,
            libc::ENOMEM,
            libc::EACCES,
            libc::EINVAL,
            libc::EKEYREVOKED,
        ] {
            assert!(!has_no_keys(Some(error)), "{error}");
        }
        assert!(!has_no_keys(None));
    }
}
