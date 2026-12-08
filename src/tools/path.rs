//! How the file is opened that an agent names by a path of its commands.
//!
//! The agent has written this path, and it leads through folders in which a command can change
//! everything while the app looks. The app has the rights of the operator, so only what is
//! checked here keeps an agent from other files.

use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use super::Failure;
use super::answer::not_allowed;
use super::files::refused;
use crate::access::Checked;
use crate::files::{FileError, MAX_SIZE};

/// The home of the agent, as its commands see it.
const HOME: &str = "/home/agent";
/// If something on the computer is renamed or mounted at that moment, the kernel cannot say
/// where `..` leads, and wants to be asked again. More than enough for that.
const ATTEMPTS: usize = 1000;

/// Reads the file that has this path for the commands of an agent with these folders, the
/// working folder first, and this home.
pub(super) fn read_from(from: &Path, folders: &[Checked], home: &Path) -> Result<Vec<u8>, Failure> {
    let outside = || {
        not_allowed(
            "This path leads out of your folders or through a link. A file can come from your \
             working folder, from one of your other folders or from /home/agent. Copy it there \
             with a command first."
                .to_owned(),
        )
    };
    let not_there = || {
        let problem = "There is no such file. Write the path as a command sees it, from your \
                       working folder on or as a whole, and without ~.";
        Failure::Refused("not_found", problem.to_owned())
    };
    let whole = match folders.first() {
        Some(work_dir) => work_dir.path.join(from),
        None => from.to_owned(),
    };
    // First, because in the sandbox they are on top of the home.
    let folder = folders.iter().find_map(|folder| {
        let way = whole.strip_prefix(&folder.path).ok()?;
        Some((&*folder.path, Some((folder.device, folder.inode)), way))
    });
    let in_home = || Some((home, None, whole.strip_prefix(HOME).ok()?));
    let (folder, number, way) = folder.or_else(in_home).ok_or_else(outside)?;

    let opened = open_folder(folder, number).and_then(|folder| open_below(&folder, way));
    let file = opened.map_err(|error| match error.raw_os_error() {
        Some(libc::ELOOP | libc::EXDEV) => outside(),
        Some(libc::ENOENT | libc::ENOTDIR | libc::ENAMETOOLONG) => not_there(),
        // A socket.
        Some(libc::ENXIO) => not_a_file(),
        _ => not_allowed(format!("This file cannot be opened: {error}.")),
    })?;
    let cannot_read = |error| not_allowed(format!("This file cannot be read: {error}."));
    let data = file.metadata().map_err(cannot_read)?;
    if !data.is_file() {
        return Err(not_a_file());
    }
    // It can grow while it is read.
    let most = MAX_SIZE as u64;
    let mut content = Vec::new();
    if data.len() <= most {
        let read = file.take(most + 1).read_to_end(&mut content);
        read.map_err(cannot_read)?;
    }
    if data.len() > most || content.len() > MAX_SIZE {
        return Err(refused(&FileError::TooLarge));
    }
    Ok(content)
}

fn not_a_file() -> Failure {
    let problem = "This is no regular file. To hand over a folder, make an archive of it with a \
                   command first.";
    Failure::Refused("not_a_file", problem.to_owned())
}

/// Opens a folder of the agent only to find what is in it. `number` are the device and the
/// inode of the one that was checked.
fn open_folder(path: &Path, number: Option<(u64, u64)>) -> io::Result<File> {
    let folder = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let data = folder.metadata()?;
    if number.is_some_and(|number| number != (data.dev(), data.ino())) {
        return Err(io::Error::other("its folder is another one now"));
    }
    Ok(folder)
}

/// Opens a file to read it. The kernel itself makes sure that the way there never leaves the
/// folder and has no link, whatever a command changes meanwhile.
fn open_below(folder: &File, way: &Path) -> io::Result<File> {
    let way = match way.as_os_str().as_bytes() {
        b"" => b".",
        way => way,
    };
    let way = CString::new(way)?;
    // SAFETY: it has only numbers, and may get more of them. Zero is the default of each.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    // Without waiting for the other side of a pipe. No program that starts now gets it.
    how.flags = (libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
    let open = || {
        // SAFETY: the path ends with a zero, and both it and the structure outlive the call.
        let number = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                folder.as_raw_fd(),
                way.as_ptr(),
                &how,
                size_of::<libc::open_how>(),
            )
        };
        match number {
            -1 => Err(io::Error::last_os_error()),
            // SAFETY: it was opened just now, and nobody else has it.
            number => Ok(unsafe { File::from_raw_fd(number as i32) }),
        }
    };
    let mut file = open();
    for _ in 1..ATTEMPTS {
        match &file {
            Err(error) if error.kind() == ErrorKind::WouldBlock => file = open(),
            _ => break,
        }
    }
    file
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use super::*;

    /// Between the look at the folders of an agent and this, there can be another one with
    /// the same path.
    #[test]
    fn only_the_folder_that_was_checked_is_opened() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("folder");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("file"), "content").unwrap();
        let data = path.metadata().unwrap();
        let (device, inode) = (data.dev(), data.ino());

        let folder = open_folder(&path, Some((device, inode))).unwrap();
        let file = open_below(&folder, Path::new("file")).unwrap();
        assert_eq!(io::read_to_string(file).unwrap(), "content");

        for other in [(device, inode + 1), (device + 1, inode)] {
            assert!(open_folder(&path, Some(other)).is_err());
        }
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open_folder(&link, None).is_err());
    }

    /// Whatever it is, and wherever.
    #[test]
    fn a_way_back_works_while_names_change() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("folder")).unwrap();
        std::fs::write(tmp.path().join("file"), "content").unwrap();
        let folder = open_folder(tmp.path(), None).unwrap();
        let done = AtomicBool::new(false);
        let [one, other] = ["one", "other"].map(|name| tmp.path().join(name));
        std::fs::write(&one, "").unwrap();

        thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    std::fs::rename(&one, &other).unwrap();
                    std::fs::rename(&other, &one).unwrap();
                }
            });
            let open = |_| open_below(&folder, Path::new("folder/../file"));
            let failed = (0..20_000).map(open).filter_map(Result::err).count();
            done.store(true, Ordering::Relaxed);
            assert_eq!(failed, 0);
        });
    }
}
