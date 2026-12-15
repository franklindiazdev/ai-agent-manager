//! The part that runs inside the sandbox. Programs can only be given a network
//! address for their proxy, so this passes connections to an address inside on to
//! the proxy's socket.
//!
//! For a command of an agent, it also makes sure that the sandbox has what was
//! checked, and sets what holds for the program alone.

use std::convert::Infallible;
use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, UnixStream};
use tokio::process::Command;
use tokio::time::sleep;

use super::proxy::tunnel;
use super::{CHANNEL_DIR, PROXY_ADDRESS, PROXY_SOCKET, exit_code, filter, new_session};

/// The file with a [`Start`] in the channel folder.
pub(crate) const START: &str = "start.json";

/// What to check and to run in the sandbox of a command.
#[derive(Deserialize, Serialize)]
pub(crate) struct Start {
    pub(crate) mounts: Vec<Mount>,
    /// The program with its arguments. Everyone on this computer can read them.
    pub(crate) program: Vec<String>,
    pub(crate) work_dir: PathBuf,
    /// Whether there is a way to a proxy.
    pub(crate) proxy: bool,
    /// The most bytes that a file can have.
    pub(crate) file_limit: u64,
}

/// A folder or a file of the operator that must be exactly the one that the app has
/// checked. By its path alone, Bubblewrap could have got another one.
#[derive(Deserialize, Serialize)]
pub(crate) struct Mount {
    pub(crate) path: PathBuf,
    pub(crate) device: u64,
    pub(crate) inode: u64,
    pub(crate) read_only: bool,
}

impl Mount {
    fn check(&self) -> anyhow::Result<()> {
        let path = self.path.display();
        let failed = || format!("cannot look at {path}");
        // Both answers are about the same thing, even if its path leads to another
        // one meanwhile.
        let opened = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(&self.path)
            .with_context(failed)?;
        let data = opened.metadata().with_context(failed)?;
        ensure!(
            (data.dev(), data.ino()) == (self.device, self.inode),
            "{path} is not the one that was checked"
        );
        let mut mount = MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: the file is open, and the call fills the whole structure or fails.
        let mount = unsafe {
            match libc::fstatvfs(opened.as_raw_fd(), mount.as_mut_ptr()) {
                0 => mount.assume_init(),
                _ => return Err(io::Error::last_os_error()).with_context(failed),
            }
        };
        ensure!(
            !self.read_only || mount.f_flag & libc::ST_RDONLY != 0,
            "{path} is not protected"
        );
        Ok(())
    }
}

/// Runs `program` with a way to the proxy, and returns its exit code. The
/// sandbox ends when this process does, whatever else still runs in it.
pub async fn run(program: OsString, args: impl Iterator<Item = OsString>) -> anyhow::Result<i32> {
    filter::check()?;
    let listener = listen().await?;
    let mut command = Command::new(program);
    command.args(args);
    follow(command, Some(listener)).await
}

/// Runs a command of an agent as [`Start`] says, and returns its exit code.
///
/// Right before it starts the program, it writes to `mark` and closes it. That is a
/// socket and not a pipe or a file: what was written is with the app at once. Nobody
/// here can take it back, also not through another process that still has it open.
pub async fn run_command(mark: RawFd) -> anyhow::Result<i32> {
    // SAFETY: opened by the app for this process, and used nowhere else.
    let mut mark = unsafe { net::UnixStream::from_raw_fd(mark) };
    filter::check()?;
    let file = Path::new(CHANNEL_DIR).join(START);
    let start = fs::read(&file).with_context(|| format!("cannot read {}", file.display()))?;
    let start: Start = serde_json::from_slice(&start)?;
    for mount in &start.mounts {
        mount.check()?;
    }
    set_limit(libc::RLIMIT_FSIZE, start.file_limit)?;
    set_limit(libc::RLIMIT_CORE, 0)?;
    // That of the app makes everything private. Here it would surprise the operator:
    // a website that an agent made, for example, could not be read by its server.
    // SAFETY: umask only changes the process file mode mask and cannot fail.
    unsafe { libc::umask(0o022) };
    let listener = if start.proxy {
        Some(listen().await?)
    } else {
        None
    };

    let work_dir = &start.work_dir;
    env::set_current_dir(work_dir)
        .with_context(|| format!("cannot enter {}", work_dir.display()))?;
    let (program, args) = start.program.split_first().context("no program to run")?;
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null());
    // SAFETY: this process has only one thread, so everything is allowed after a
    // fork.
    unsafe { command.pre_exec(prefer_when_out_of_memory) };
    mark.write_all(b"!").context("the app is gone")?;
    drop(mark);
    follow(command, listener).await
}

/// Opens a connection through the proxy, for a program that does not know proxies.
/// If it is refused, the error is the sentence of the proxy that says why.
pub fn connect(host: &str, port: &str) -> anyhow::Result<net::UnixStream> {
    let mut stream = match net::UnixStream::connect(proxy()) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            bail!("This agent has no internet.")
        }
        stream => stream.context("cannot reach the proxy")?,
    };
    // An IPv6 address, whose colons would look like one before a port.
    let host = match host.contains(':') {
        true => format!("[{host}]"),
        false => host.to_owned(),
    };
    write!(stream, "CONNECT {host}:{port} HTTP/1.1\r\n\r\n")?;
    // One by one, because what comes after the head is already from the server.
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        let read = stream.read_exact(&mut byte);
        read.context("the proxy gave no answer")?;
        head.extend(byte);
    }
    if head.starts_with(b"HTTP/1.1 200 ") {
        return Ok(stream);
    }
    let mut reason = String::new();
    stream.read_to_string(&mut reason)?;
    let reason = reason.trim_end();
    bail!(
        "{}",
        reason.strip_prefix("AI Agent Manager: ").unwrap_or(reason)
    )
}

/// If memory runs out, the system ends this process and what it starts before the
/// parts of the app around it, which have to tell the reason.
fn prefer_when_out_of_memory() -> io::Result<()> {
    fs::write("/proc/self/oom_score_adj", "1000")
}

/// Sets a limit for this process and what it starts. None of them can raise it.
fn set_limit(resource: libc::__rlimit_resource_t, value: u64) -> anyhow::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: value,
        rlim_max: value,
    };
    // SAFETY: the structure outlives the call.
    match unsafe { libc::setrlimit(resource, &limit) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()).context("cannot set a limit"),
    }
}

/// The socket of the proxy, as seen from inside.
fn proxy() -> PathBuf {
    Path::new(CHANNEL_DIR).join(PROXY_SOCKET)
}

/// Opens the address that programs know as their proxy.
async fn listen() -> anyhow::Result<TcpListener> {
    let proxy = proxy();
    UnixStream::connect(&proxy)
        .await
        .with_context(|| format!("cannot reach the proxy at {}", proxy.display()))?;
    TcpListener::bind(PROXY_ADDRESS)
        .await
        .with_context(|| format!("cannot listen on {PROXY_ADDRESS}"))
}

/// Runs a program to its end. Until then, it has a way to the proxy if there is a
/// `listener` for it.
async fn follow(mut command: Command, listener: Option<TcpListener>) -> anyhow::Result<i32> {
    // A signal to group 0 reaches the whole group of the sender, even those that
    // it cannot see. In this group that would be the watcher outside, which must
    // not be stopped. From another session, there is no way back into the group.
    // SAFETY: only makes a system call, which is allowed after a fork.
    unsafe { command.pre_exec(new_session) };
    let mut program = command
        .spawn()
        .with_context(|| format!("cannot run {}", command.as_std().get_program().display()))?;
    let Some(listener) = listener else {
        return Ok(exit_code(program.wait().await?));
    };
    let status = tokio::select! {
        status = program.wait() => status?,
        never = forward(listener) => match never {},
    };
    Ok(exit_code(status))
}

/// Connects each client to the proxy.
async fn forward(listener: TcpListener) -> Infallible {
    loop {
        match listener.accept().await {
            Ok((client, _)) => {
                tokio::spawn(async move {
                    // Without the proxy, the client sees its connection close.
                    if let Ok(proxy) = UnixStream::connect(proxy()).await {
                        tunnel(client, proxy).await;
                    }
                });
            }
            Err(error) => {
                eprintln!("cannot accept a connection for the proxy: {error}");
                // Such as too many open files, which does not pass at once.
                sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    /// The app knows a repository by its path, and somebody else may put another
    /// one there while Bubblewrap starts, and then the right one again. That one is
    /// not protected.
    #[test]
    fn a_mount_must_be_the_right_one_and_read_only() {
        let tmp = TempDir::new().unwrap();
        let data = fs::metadata(tmp.path()).unwrap();
        let mount = |inode, read_only| Mount {
            path: tmp.path().to_owned(),
            device: data.dev(),
            inode,
            read_only,
        };

        mount(data.ino(), false).check().unwrap();
        let other = mount(data.ino() + 1, false).check().unwrap_err();
        assert!(
            other
                .to_string()
                .ends_with("is not the one that was checked")
        );
        let open = mount(data.ino(), true).check().unwrap_err();
        assert!(open.to_string().ends_with("is not protected"));
    }
}
