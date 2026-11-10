//! The private folder of one run of a program in a sandbox, from its creation to
//! its removal.
//!
//! The program can write there and is not trusted. So it decides what has to be
//! removed: folders that nobody may enter, links to other places, or folders in
//! folders without end. That also holds for single things in a folder that stays.

use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind};
use std::mem;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use tokio::runtime::Handle;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use uuid::Uuid;

use crate::config::Config;
use crate::sandbox::PROXY_SOCKET;
use crate::tools;

/// The channel folder of a run without the tools of an agent, in the folder of that
/// run.
pub(crate) const CHANNEL: &str = "channel";
/// The room for a socket path on Linux, including the byte that ends it.
const SOCKET_PATH_BYTES: usize = 108;
/// How long the end of a run waits for the removal, which then goes on alone.
const WAIT: Duration = Duration::from_secs(1);
/// How often a removal is tried, and the time in between. A program that was just
/// killed may still write for a moment.
const ATTEMPTS: usize = 100;
const NEXT_ATTEMPT: Duration = Duration::from_millis(10);

/// A private folder with a new name in the runtime folder. It is removed when
/// this is dropped, but if a runtime is there, only a moment later.
pub(crate) struct RunFolder {
    /// Empty once the removal has begun.
    path: PathBuf,
}

impl RunFolder {
    /// `socket` is a path in the folder that is going to be a socket.
    pub(crate) fn create(config: &Config, socket: &Path) -> anyhow::Result<RunFolder> {
        // Absolute, because the path is also used from other working folders.
        let root = std::path::absolute(&config.runtime_dir)?;
        let path = root.join(Uuid::new_v4().simple().to_string());
        let socket = path.join(socket);
        ensure!(
            socket.as_os_str().len() < SOCKET_PATH_BYTES,
            "the socket path {} is too long for a Unix socket (over {} bytes): use a shorter \
             XDG_RUNTIME_DIR or data folder",
            socket.display(),
            SOCKET_PATH_BYTES - 1
        );

        let mut private = DirBuilder::new();
        private.mode(0o700);
        private
            .recursive(true)
            .create(&root)
            .with_context(|| format!("cannot create {}", root.display()))?;
        fs::set_permissions(&root, Permissions::from_mode(0o700))
            .with_context(|| format!("cannot set permissions on {}", root.display()))?;
        private
            .recursive(false)
            .create(&path)
            .with_context(|| format!("cannot create {}", path.display()))?;
        Ok(RunFolder { path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Removes the folder and waits for that, but not longer than a second.
    pub(crate) async fn remove(&mut self) {
        let path = mem::take(&mut self.path);
        // How long it takes is up to the program that wrote there.
        let removal = spawn_blocking(move || remove_or_report(&path));
        let _ = timeout(WAIT, removal).await;
    }
}

impl Drop for RunFolder {
    fn drop(&mut self) {
        let path = mem::take(&mut self.path);
        if !path.as_os_str().is_empty() {
            remove_later(path);
        }
    }
}

/// Removes a folder without waiting for that, unless there is no runtime. For a drop.
pub(crate) fn remove_later(folder: PathBuf) {
    match Handle::try_current() {
        Ok(runtime) => {
            runtime.spawn_blocking(move || remove_or_report(&folder));
        }
        Err(_) => remove_or_report(&folder),
    }
}

fn remove_or_report(folder: &Path) {
    if let Err(error) = remove(folder) {
        eprintln!("cannot remove {}: {error}", folder.display());
    }
}

/// Removes the folders of runs that were left when the program was stopped.
/// Another running copy keeps its own, on which it listens. A folder that cannot
/// be removed does not keep the others, and is in the error at the end.
pub fn remove_leftovers(config: &Config) -> anyhow::Result<()> {
    let root = &config.runtime_dir;
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", root.display()));
        }
    };
    let mut failures = Vec::new();
    for entry in entries {
        // Without the entry there is no other path to name.
        let path = entry.as_ref().map_or(root.clone(), |entry| entry.path());
        let removed = entry.and_then(|entry| {
            if entry.file_type()?.is_dir() && !in_use(&path) {
                remove(&path)?;
            }
            Ok(())
        });
        if let Err(error) = removed {
            failures.push(format!("{}: {error}", path.display()));
        }
    }
    if !failures.is_empty() {
        bail!("{}", failures.join(", "));
    }
    Ok(())
}

fn in_use(folder: &Path) -> bool {
    let sockets = [
        folder.join(tools::SOCKET),
        folder.join(CHANNEL).join(PROXY_SOCKET),
    ];
    sockets.iter().any(|s| UnixStream::connect(s).is_ok())
}

/// Removes a folder whatever is in it, and nothing outside it. Fine if there is
/// none. Takes as long as there are things to remove, so it is not for an async
/// thread.
pub(crate) fn remove(folder: &Path) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        match try_to_remove(folder) {
            Err(_) if attempt < ATTEMPTS => attempt += 1,
            outcome => return outcome,
        }
        thread::sleep(NEXT_ATTEMPT);
    }
}

/// Removes files and folders with these names from the folder that is at `way` in
/// `root`, and nothing outside it. Fine if something is not there.
///
/// A link in the place of one of them is removed, and not what it leads to. A link
/// on the way is an error. Tried only once, because nothing may be writing there.
pub(crate) fn remove_inside(root: &Path, way: &[&str], names: &[String]) -> io::Result<()> {
    let mut path = root.to_owned();
    // Stays open, because the next path goes through it.
    let mut opened;
    for name in way {
        opened = match open_up(&path.join(name)) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            folder => folder?,
        };
        path = contents(&opened);
    }
    for name in names {
        let path = path.join(name);
        match fs::remove_file(&path) {
            Err(error) if error.kind() == ErrorKind::IsADirectory => try_to_remove(&path)?,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            removed => removed?,
        }
    }
    Ok(())
}

/// Does not go down into folders, because it may be a very long way. The standard
/// library does, and a tree that is deep enough ends the whole app. Instead, every
/// folder inside is moved up to the top, and is there when its turn comes.
fn try_to_remove(folder: &Path) -> io::Result<()> {
    let top = match open_up(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        top => top?,
    };
    // Nothing that is there already has such a name.
    let prefix = Uuid::new_v4().simple().to_string();
    let moved = |number: u64| contents(&top).join(format!("{prefix}-{number}"));
    let mut found = 0;
    let mut empty = |folder: &File| -> io::Result<u64> {
        for entry in fs::read_dir(contents(folder))? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                // A link itself, and not what it leads to.
                fs::remove_file(entry.path())?;
            } else if !entry.file_name().to_string_lossy().starts_with(&prefix) {
                // Only who may write to a folder can move it.
                open_up(&entry.path())?;
                fs::rename(entry.path(), moved(found))?;
                found += 1;
            }
        }
        Ok(found)
    };

    let mut waiting = empty(&top)?;
    let mut number = 0;
    while number < waiting {
        let folder = moved(number);
        waiting = empty(&open_up(&folder)?)?;
        fs::remove_dir(folder)?;
        number += 1;
    }
    fs::remove_dir(folder)
}

/// Opens a folder and lets its owner do everything with it. A link is refused.
///
/// The mode is changed through the open folder and not by its name, which could
/// have become a link in the meantime.
fn open_up(folder: &Path) -> io::Result<File> {
    let folder = OpenOptions::new()
        .read(true)
        // Works without any rights to the folder itself.
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(folder)?;
    fs::set_permissions(contents(&folder), Permissions::from_mode(0o700))?;
    Ok(folder)
}

/// A path to an open folder that does not depend on its name or its depth.
pub(crate) fn contents(folder: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", folder.as_raw_fd()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::time::Instant;

    use tempfile::TempDir;
    use tokio::time::sleep;

    use super::*;

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn everything_in_a_folder_goes_and_nothing_else() {
        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file"), "Mine.").unwrap();
        set_mode(&outside, 0o1511);
        let folder = tmp.path().join("folder");
        for inner in ["a/b/c", "a/b/d", "a/e", "f"] {
            fs::create_dir_all(folder.join(inner)).unwrap();
            fs::write(folder.join(inner).join("file"), "").unwrap();
            symlink(&outside, folder.join(inner).join("link")).unwrap();
            symlink("/nowhere", folder.join(inner).join("dead")).unwrap();
        }
        // So many that the folder is read in parts, and later parts have some that
        // were moved.
        for number in 0..5000 {
            fs::create_dir(folder.join(format!("wide-{number}"))).unwrap();
        }
        for inner in ["a/b/c", "a/b", "a", "f", ""] {
            set_mode(&folder.join(inner), 0);
        }

        // Once is enough if nothing else writes there.
        try_to_remove(&folder).unwrap();

        assert!(!folder.exists());
        assert_eq!(mode(&outside), 0o1511);
        assert_eq!(fs::read_to_string(outside.join("file")).unwrap(), "Mine.");
        // Again, now that there is nothing.
        remove(&folder).unwrap();

        // Otherwise it would stay behind after the test.
        set_mode(&outside, 0o700);
        tmp.close().unwrap();
    }

    #[test]
    fn a_link_in_the_place_of_the_folder_is_refused() {
        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        set_mode(&outside, 0o1511);
        let link = tmp.path().join("link");
        symlink(&outside, &link).unwrap();

        assert!(open_up(&link).is_err());
        assert!(remove(&link).is_err());

        assert_eq!(mode(&outside), 0o1511);
    }

    #[test]
    fn removing_single_things_is_tried_only_once() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("file"), "").unwrap();
        // Linux empties a folder with this name, and then does not remove it.
        let names = [".".to_owned()];

        let start = Instant::now();
        remove_inside(tmp.path(), &[], &names).unwrap_err();

        assert!(start.elapsed() < NEXT_ATTEMPT * (ATTEMPTS as u32 / 2));
        assert!(!tmp.path().join("file").exists());
    }

    #[test]
    fn a_very_deep_folder_goes() {
        let tmp = TempDir::new().unwrap();
        let folder = tmp.path().join("folder");
        let (inner, outer) = (folder.join("inner"), folder.join("outer"));
        fs::create_dir_all(&inner).unwrap();
        // From the inside to the outside, because the path would be too long.
        for _ in 0..50_000 {
            fs::create_dir(&outer).unwrap();
            fs::rename(&inner, outer.join("inner")).unwrap();
            fs::rename(&outer, &inner).unwrap();
        }

        remove(&folder).unwrap();

        assert!(!folder.exists());
    }

    /// The test has one thread for everything that is async.
    #[tokio::test]
    async fn a_removal_that_takes_long_does_not_block_others() {
        for wait in [true, false] {
            let tmp = TempDir::new().unwrap();
            let path = tmp.path().join("folder");
            fs::create_dir(&path).unwrap();
            let mut folder = RunFolder { path: path.clone() };
            // For now, nothing in there can be removed.
            set_mode(tmp.path(), 0o500);

            let removal = async {
                if wait {
                    folder.remove().await;
                    assert!(!path.exists(), "it did not wait");
                } else {
                    drop(folder);
                }
            };
            let other = async {
                sleep(Duration::from_millis(100)).await;
                assert!(path.exists());
                set_mode(tmp.path(), 0o700);
            };
            tokio::join!(removal, other);

            let start = Instant::now();
            while path.exists() {
                assert!(start.elapsed() < Duration::from_secs(5), "it stayed");
                sleep(Duration::from_millis(5)).await;
            }
        }
    }
}
