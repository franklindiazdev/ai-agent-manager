//! Measures a folder that a program may fill as it likes, maybe right now.
//!
//! There may be more files in one folder than their names fit into memory, and more
//! levels than a path can name or than files can be open at once. So a folder is read
//! in parts, only the names of some folders are kept, and only a few folders are open.
//!
//! While that goes on, everything in it may be moved or removed. What is moved from a
//! place that was not looked at yet to one that already was is not seen. That cannot be
//! prevented, but it leaves a trace: both folders have changed.

use std::collections::HashSet;
use std::ffi::{CStr, OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Seek, SeekFrom};
use std::mem::{self, MaybeUninit};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use tokio_util::sync::CancellationToken;

use crate::run_folder::contents;

/// How often a folder is measured, at once one after the other, until nothing in it has
/// changed meanwhile.
const TRIES: usize = 3;
/// How much of a folder is read at once.
const READ_BYTES: usize = 32 * 1024;
/// How many bytes the names of the folders whose turn has not come may have. When they
/// have more, the rest is read later.
const MAX_NAMES: usize = 1024 * 1024;
/// What is even deeper is left out.
const MAX_LEVELS: usize = 100_000;
/// Of the folders around the one that is looked at, so many of the outermost stay open,
/// and so many of the innermost. So there is a way back to them when a folder was moved.
const KEPT_OPEN: usize = 16;
/// Files from this size on, those with several names, and all folders are recognized when
/// they are found again, for example because they were moved. Of others, it would take many
/// to matter.
const LARGE_FILE: u64 = 64 * 1024;
/// How many are remembered for that, so that it needs no more than a few megabytes.
const MAX_KNOWN: usize = 400_000;

#[derive(Debug, PartialEq)]
pub(super) struct Size {
    pub(super) bytes: u64,
    /// Whether nothing of what was there can be missing. If not, there may be more, but
    /// not less.
    pub(super) is_whole: bool,
}

/// The folder that is looked at, or one of those around it.
struct Level {
    inode: u64,
    /// Only for one around it, and only for some of them, see `KEPT_OPEN`.
    folder: Option<File>,
    /// Folders in it that are not counted yet.
    waiting: Vec<OsString>,
    /// Where to read on in it, if there is more.
    position: Option<u64>,
}

impl Level {
    fn new(folder: &Metadata) -> Level {
        Level {
            inode: folder.ino(),
            folder: None,
            waiting: Vec::new(),
            position: Some(0),
        }
    }
}

/// The space that everything in a folder takes, but not the folder itself. 0 if it
/// does not exist. Once that is more than `most`, it stops, and what it returns only
/// means that. It also stops early with `stop`.
///
/// Follows no links and stays on its disk. If something moves meanwhile, it begins
/// again, but not without end.
pub(super) fn measure(folder: &Path, most: u64, stop: &CancellationToken) -> io::Result<Size> {
    let mut largest = once(folder, most, stop, MAX_NAMES)?;
    for _ in 1..TRIES {
        if largest.is_whole || largest.bytes > most || stop.is_cancelled() {
            break;
        }
        let size = once(folder, most, stop, MAX_NAMES)?;
        if size.is_whole || size.bytes > largest.bytes {
            largest = size;
        }
    }
    Ok(largest)
}

fn once(folder: &Path, most: u64, stop: &CancellationToken, max_names: usize) -> io::Result<Size> {
    let start = now()?;
    let mut here = match open(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(Size {
                bytes: 0,
                is_whole: true,
            });
        }
        folder => folder?,
    };
    let data = here.metadata()?;
    let device = data.dev();
    let mut known = Known::new(MAX_KNOWN);
    known.is_new(&data);
    let mut level = Level::new(&data);
    let mut above: Vec<Level> = Vec::new();
    let mut buffer = vec![0; READ_BYTES];
    // The bytes of all names that are kept.
    let mut names = 0;
    let mut bytes = 0;
    let mut is_whole = true;
    while bytes <= most && !stop.is_cancelled() {
        if let Some(name) = level.waiting.pop() {
            names -= name.len();
            let folder = open(&contents(&here).join(name));
            let Ok((data, folder)) = folder.and_then(|folder| Ok((folder.metadata()?, folder)))
            else {
                is_whole = false;
                continue;
            };
            if !known.is_new(&data) {
                continue;
            }
            bytes += taken(&data);
            if above.len() == MAX_LEVELS {
                is_whole = false;
                continue;
            }
            let mut around = mem::replace(&mut level, Level::new(&data));
            around.folder = Some(mem::replace(&mut here, folder));
            above.push(around);
            if let Some(middle) = above.len().checked_sub(KEPT_OPEN + 1)
                && middle >= KEPT_OPEN
            {
                above[middle].folder = None;
            }
        } else if let Some(position) = level.position.take() {
            let read = here.seek(SeekFrom::Start(position));
            let Ok(read) = read.and_then(|_| read_entries(&here, &mut buffer)) else {
                // Usually because it was removed. Then this is its end.
                is_whole = false;
                continue;
            };
            for (name, next) in entries(&buffer[..read]) {
                level.position = Some(next);
                let Ok(data) = contents(&here).join(name).symlink_metadata() else {
                    is_whole = false;
                    continue;
                };
                if !data.is_dir() {
                    bytes += known.adds(&data);
                } else if name != "." && name != ".." && data.dev() == device {
                    names += name.len();
                    level.waiting.push(name.to_owned());
                    if names > max_names {
                        break;
                    }
                }
            }
            debug_assert!(names <= max_names + libc::NAME_MAX as usize);
        } else {
            is_whole &= !has_changed(&here, start);
            loop {
                let Some(mut around) = above.pop() else {
                    return Ok(Size { bytes, is_whole });
                };
                let folder = around.folder.take();
                if let Some(folder) = folder.or_else(|| parent(&here, around.inode)) {
                    (here, level) = (folder, around);
                    break;
                }
                // There is no way back to this one, but to one around it.
                is_whole = false;
                names -= around.waiting.iter().map(|name| name.len()).sum::<usize>();
            }
        }
    }
    Ok(Size {
        bytes,
        is_whole: false,
    })
}

/// What it takes, and not how long it says it is.
fn taken(data: &Metadata) -> u64 {
    data.blocks() * 512
}

/// The folder around this one, if it is still the one with this inode. When somebody has
/// moved this one, that is another one, and maybe that way leads out.
fn parent(folder: &File, inode: u64) -> Option<File> {
    let parent = open(&contents(folder).join("..")).ok()?;
    (parent.metadata().ok()?.ino() == inode).then_some(parent)
}

/// The inodes that were counted.
struct Known {
    inodes: HashSet<u64>,
    /// How many it can remember.
    most: usize,
}

impl Known {
    fn new(most: usize) -> Known {
        Known {
            inodes: HashSet::new(),
            most,
        }
    }

    /// Also for one that was counted but could not be remembered.
    fn is_new(&mut self, data: &Metadata) -> bool {
        match self.inodes.len() < self.most {
            true => self.inodes.insert(data.ino()),
            false => !self.inodes.contains(&data.ino()),
        }
    }

    /// The bytes that one name of a file adds to the sum. The first one adds all of them.
    ///
    /// A part for each name would be wrong: a program can give a file many more names while
    /// this goes on, and then hardly anything of it would be counted.
    fn adds(&mut self, file: &Metadata) -> u64 {
        let names = file.nlink().max(1);
        if names == 1 && taken(file) < LARGE_FILE {
            return taken(file);
        }
        if !self.is_new(file) {
            return 0;
        }
        match self.inodes.contains(&file.ino()) {
            true => taken(file),
            // Nobody will know it at its next name.
            false => taken(file) / names,
        }
    }
}

/// The seconds and nanoseconds of a moment.
type Time = (i64, i64);

/// The clock that disks use for the times of files. It is a little behind others.
fn now() -> io::Result<Time> {
    let mut time = MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: the call fills the whole structure or fails.
    let time = unsafe {
        match libc::clock_gettime(libc::CLOCK_REALTIME_COARSE, time.as_mut_ptr()) {
            0 => time.assume_init(),
            _ => return Err(io::Error::last_os_error()),
        }
    };
    Ok((time.tv_sec, time.tv_nsec))
}

/// Whether a name in this folder was made, moved or removed since then, or the folder
/// itself was moved. A program can set other times of a folder as it likes, but not this
/// one.
fn has_changed(folder: &File, since: Time) -> bool {
    let data = folder.metadata();
    data.map_or(true, |data| (data.ctime(), data.ctime_nsec()) >= since)
}

/// Fills `buffer` with the next entries of a folder, and returns how many bytes they
/// have. The standard library cannot go on later where it has stopped.
fn read_entries(folder: &File, buffer: &mut [u8]) -> io::Result<usize> {
    let (call, number) = (libc::SYS_getdents64, folder.as_raw_fd());
    // SAFETY: the buffer is as long as it says, and nothing else uses it meanwhile.
    let read = unsafe { libc::syscall(call, number, buffer.as_mut_ptr(), buffer.len()) };
    usize::try_from(read).map_err(|_| io::Error::last_os_error())
}

/// The name of each entry, and where to read on after it. An entry has the number of
/// the file (8 bytes), that position (8), its own length (2), a type (1), and the name
/// with a 0 at its end.
fn entries(mut buffer: &[u8]) -> impl Iterator<Item = (&OsStr, u64)> {
    std::iter::from_fn(move || {
        let position = u64::from_ne_bytes(buffer.get(8..16)?.try_into().ok()?);
        let length = u16::from_ne_bytes(buffer.get(16..18)?.try_into().ok()?);
        let (entry, rest) = buffer.split_at_checked(length.into())?;
        buffer = rest;
        let name = CStr::from_bytes_until_nul(entry.get(19..)?).ok()?;
        Some((OsStr::from_bytes(name.to_bytes()), position))
    })
}

/// Opens a folder to look at what is in it. A link is refused. If its owner took
/// the rights for that away, they are given back, because otherwise nobody would
/// see what is in there.
fn open(folder: &Path) -> io::Result<File> {
    let with = |flags| {
        let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW | flags;
        OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(folder)
    };
    let closed = with(libc::O_PATH)?;
    let mode = closed.metadata()?.permissions().mode();
    if mode & 0o500 != 0o500 {
        fs::set_permissions(contents(&closed), Permissions::from_mode(mode | 0o500))?;
    }
    with(0)
}

#[cfg(test)]
mod tests {
    use std::ops::Range;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use tempfile::TempDir;

    use super::*;

    const BLOCK: usize = 64 * 1024;

    fn measured(folder: &Path) -> u64 {
        measure(folder, u64::MAX, &CancellationToken::new())
            .unwrap()
            .bytes
    }

    /// What so many small folders take. Nothing on some disks.
    fn folders(number: u64) -> u64 {
        let tmp = TempDir::new().unwrap();
        number * fs::metadata(tmp.path()).unwrap().blocks() * 512
    }

    fn write(path: &Path, bytes: usize) {
        fs::write(path, vec![b'x'; bytes]).unwrap();
        // Some disks only know how much space it takes once it is written.
        File::open(path).unwrap().sync_all().unwrap();
    }

    #[test]
    fn a_folder_has_the_size_of_what_is_in_it() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        assert_eq!(measured(&home), 0);
        fs::create_dir(&home).unwrap();
        assert_eq!(measured(&home), 0);
        fs::create_dir_all(home.join("a/b")).unwrap();
        fs::create_dir_all(home.join("c")).unwrap();
        assert_eq!(measured(&home), folders(3));

        write(&tmp.path().join("outside"), 10 * BLOCK);
        symlink(tmp.path().join("outside"), home.join("link")).unwrap();
        symlink(tmp.path(), home.join("c/folder")).unwrap();
        write(&home.join("a/b/file"), 2 * BLOCK);
        write(&home.join("c/file"), BLOCK);
        // The same file again, and one that is mostly empty.
        fs::hard_link(home.join("c/file"), home.join("a/second")).unwrap();
        let long = File::create(home.join("long")).unwrap();
        long.set_len(1 << 40).unwrap();

        let size = (measured(&home) - folders(3)) as usize;
        // Links may take some space of their own.
        assert!((3 * BLOCK..4 * BLOCK).contains(&size), "{size}");
    }

    #[test]
    fn what_is_hidden_counts() {
        let tmp = TempDir::new().unwrap();
        let closed = tmp.path().join("a/closed");
        fs::create_dir_all(closed.join("inner")).unwrap();
        write(&closed.join("inner/file"), BLOCK);
        for folder in [closed.join("inner"), closed, tmp.path().join("a")] {
            fs::set_permissions(folder, Permissions::from_mode(0o000)).unwrap();
        }

        assert_eq!(measured(tmp.path()), BLOCK as u64 + folders(3));
        // What the owner cannot change cannot be removed with the rest.
        for folder in ["a", "a/closed", "a/closed/inner"] {
            let folder = tmp.path().join(folder);
            fs::set_permissions(folder, Permissions::from_mode(0o700)).unwrap();
        }
        let path = tmp.path().to_owned();
        drop(tmp);
        assert!(!path.exists());
    }

    /// Longer than any path, and more than files can be open.
    #[test]
    fn a_very_deep_folder_is_measured() {
        let tmp = TempDir::new().unwrap();
        let (inner, outer) = (tmp.path().join("inner"), tmp.path().join("outer"));
        fs::create_dir(&inner).unwrap();
        write(&inner.join("file"), BLOCK);
        for _ in 0..5000 {
            fs::create_dir(&outer).unwrap();
            fs::rename(&inner, outer.join("inner")).unwrap();
            fs::rename(&outer, &inner).unwrap();
        }
        write(&tmp.path().join("file"), BLOCK);

        assert_eq!(measured(tmp.path()), 2 * BLOCK as u64 + folders(5001));
    }

    /// So many that one part does not have all of them, and with room for the names of
    /// all, of three, and of one at a time.
    #[test]
    fn a_folder_with_very_many_entries_is_measured() {
        let tmp = TempDir::new().unwrap();
        let name = |n: usize| format!("{n:0>200}");
        for n in 0..300 {
            fs::create_dir_all(tmp.path().join(name(n)).join("inner")).unwrap();
            fs::write(tmp.path().join(format!("file-{n}")), "x").unwrap();
            fs::write(tmp.path().join(name(n)).join("inner/file"), "x").unwrap();
        }
        write(&tmp.path().join(name(299)).join("last"), BLOCK);
        File::open(tmp.path()).unwrap().sync_all().unwrap();
        let expected = measured(tmp.path());
        assert!(expected >= BLOCK as u64 + folders(600));

        for max_names in [500, 0] {
            let size = once(tmp.path(), u64::MAX, &CancellationToken::new(), max_names);
            assert_eq!(size.unwrap().bytes, expected);
        }
    }

    #[test]
    fn it_stops_when_it_knows_enough() {
        let tmp = TempDir::new().unwrap();
        for n in 0..50 {
            fs::create_dir(tmp.path().join(n.to_string())).unwrap();
            write(&tmp.path().join(n.to_string()).join("file"), BLOCK);
        }
        let all = measured(tmp.path());

        let most = 3 * BLOCK as u64;
        let more = measure(tmp.path(), most, &CancellationToken::new()).unwrap();
        assert!(more.bytes > most && more.bytes < all, "{more:?}");
        assert!(!more.is_whole);
        let exactly = measure(tmp.path(), all, &CancellationToken::new()).unwrap();
        assert_eq!(exactly.bytes, all);

        let stop = CancellationToken::new();
        stop.cancel();
        let nothing = measure(tmp.path(), u64::MAX, &stop).unwrap();
        assert_eq!((nothing.bytes, nothing.is_whole), (0, false));
    }

    /// Measures `home` a hundred times while each of `changes` runs again and again in
    /// a thread of its own.
    fn measured_during(home: &Path, changes: Vec<Box<dyn Fn() + Send + '_>>) -> Vec<Size> {
        let is_over = AtomicBool::new(false);
        thread::scope(|scope| {
            for change in changes {
                scope.spawn(|| {
                    // In here, so that it is dropped with the thread.
                    let change = change;
                    while !is_over.load(Ordering::Relaxed) {
                        change();
                    }
                });
            }
            let measured = (0..100).map(|_| once(home, u64::MAX, &CancellationToken::new(), 1000));
            let measured: Vec<_> = measured.collect();
            is_over.store(true, Ordering::Relaxed);
            measured.into_iter().map(Result::unwrap).collect()
        })
    }

    /// Makes folders with a file in each.
    fn fill(folder: &Path, names: Range<usize>) {
        for name in names {
            let inner = folder.join(name.to_string()).join("inner");
            fs::create_dir_all(&inner).unwrap();
            write(&inner.join("file"), BLOCK);
        }
    }

    #[test]
    fn folders_that_come_and_go_hide_nothing_else() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        fill(home, 0..20);
        let stays = measured(home);
        let changes = (0..16).map(|n| -> Box<dyn Fn() + Send> {
            let folder = home.join(format!("{n}/busy"));
            Box::new(move || {
                fs::create_dir_all(folder.join("a/b")).unwrap();
                fs::remove_dir_all(&folder).unwrap();
            })
        });

        let sizes = measured_during(home, changes.collect());

        for size in sizes {
            let more = size.bytes.checked_sub(stays);
            assert!(more.is_some_and(|more| more <= folders(3 * 16)), "{size:?}");
        }
    }

    /// A program can give a file more names, and take them away again, while it is counted.
    #[test]
    fn names_that_a_file_gets_meanwhile_do_not_hide_it() {
        let tmp = TempDir::new().unwrap();
        let (file, links) = (tmp.path().join("file"), tmp.path().join("links"));
        write(&file, 16 * BLOCK);
        fs::create_dir(&links).unwrap();
        let least = measured(tmp.path());
        let link = Box::new(|| {
            let links: Vec<_> = (0..50).map(|n| links.join(n.to_string())).collect();
            for link in &links {
                fs::hard_link(&file, link).unwrap();
            }
            for link in &links {
                fs::remove_file(link).unwrap();
            }
        });

        let sizes = measured_during(tmp.path(), vec![link]);

        // Nor does it count twice.
        for size in sizes {
            assert!(
                (least..2 * least).contains(&size.bytes),
                "{size:?} of {least}"
            );
        }
    }

    #[test]
    fn a_file_with_several_names_counts_once() {
        let tmp = TempDir::new().unwrap();
        for bytes in [BLOCK, 4096] {
            let names = ["one", "two"].map(|name| tmp.path().join(format!("{name}-{bytes}")));
            write(&names[0], bytes);
            fs::hard_link(&names[0], &names[1]).unwrap();
            let files = names.map(|name| fs::metadata(name).unwrap());
            let size = taken(&files[0]);
            let count = |mut known: Known| files.each_ref().map(|file| known.adds(file));

            assert_eq!(count(Known::new(1)), [size, 0]);
            // It cannot be remembered.
            assert_eq!(count(Known::new(0)), [size / 2; 2]);
        }
    }

    /// Moves folders, or a single file, between `a` and `b` in `inside`, and expects
    /// that everything else is counted but maybe `may_miss`, that nothing is counted
    /// twice, and that no sum without some of it is called whole.
    #[track_caller]
    fn assert_moves_are_noticed(home: &Path, inside: &Path, moved: &[String], may_miss: u64) {
        let (a, b) = (inside.join("a"), inside.join("b"));
        fs::create_dir_all(&b).unwrap();
        let moving = measured(&a);
        // So many that some of them have their turn after those that move.
        fill(&a, 100..120);
        fill(home, 100..120);
        let all = measured(home);
        let least = all - moving - may_miss;
        // A few threads, each with its part.
        let changes = moved.chunks(10).map(|names| -> Box<dyn Fn() + Send> {
            let (a, b) = (&a, &b);
            Box::new(move || {
                for (from, to) in [(a, b), (b, a)] {
                    for name in names {
                        fs::rename(from.join(name), to.join(name)).unwrap();
                    }
                }
            })
        });

        let sizes = measured_during(home, changes.collect());

        for size in &sizes {
            assert!((least..=all).contains(&size.bytes), "{size:?} of {all}");
            assert!(!size.is_whole || size.bytes == all, "{size:?} of {all}");
        }
        assert!(sizes.iter().any(|size| !size.is_whole));
        // Nothing moves any more. The clock of a disk is not exact, so that is not
        // certain at once.
        let start = Instant::now();
        let whole = Size {
            bytes: all,
            is_whole: true,
        };
        while measure(home, u64::MAX, &CancellationToken::new()).unwrap() != whole {
            assert!(start.elapsed() < Duration::from_secs(5));
        }
    }

    fn names(names: Range<usize>) -> Vec<String> {
        names.map(|name| name.to_string()).collect()
    }

    #[test]
    fn folders_that_move_hide_nothing_else() {
        let tmp = TempDir::new().unwrap();
        fill(&tmp.path().join("a"), 0..40);
        assert_moves_are_noticed(tmp.path(), tmp.path(), &names(0..40), 0);
    }

    /// One is easily missed without an error: it is never where somebody looks.
    #[test]
    fn a_single_folder_that_moves_is_noticed() {
        let tmp = TempDir::new().unwrap();
        fill(&tmp.path().join("a"), 0..1);
        assert_moves_are_noticed(tmp.path(), tmp.path(), &names(0..1), 0);
    }

    #[test]
    fn a_file_that_moves_is_noticed() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("a")).unwrap();
        write(&tmp.path().join("a/file"), BLOCK);
        assert_moves_are_noticed(tmp.path(), tmp.path(), &["file".to_owned()], 0);
    }

    /// Not all folders around these can be open.
    #[test]
    fn deep_folders_that_move_hide_nothing_else() {
        for (above, below) in [(100, 0), (0, 100), (50, 100)] {
            let tmp = TempDir::new().unwrap();
            let inside = tmp.path().join("deep/".repeat(above));
            for name in names(0..3) {
                fill(
                    &inside.join("a").join(name).join("deep/".repeat(below)),
                    0..1,
                );
            }
            // With many levels on both sides, there is only a way back to the outermost,
            // and not to what stays next to those that move.
            let far = u64::from(above > 0 && below > 0);
            let may_miss = far * (folders(1 + 2 * 20) + 20 * BLOCK as u64);
            assert_moves_are_noticed(tmp.path(), &inside, &names(0..3), may_miss);
        }
    }

    #[test]
    fn the_way_back_leads_only_to_the_same_folder() {
        let tmp = TempDir::new().unwrap();
        let [a, b] = ["a", "b"].map(|name| tmp.path().join(name));
        fs::create_dir_all(a.join("inner")).unwrap();
        fs::create_dir(&b).unwrap();
        let inner = open(&a.join("inner")).unwrap();
        let [a_inode, b_inode] = [&a, &b].map(|path| fs::metadata(path).unwrap().ino());
        assert!(parent(&inner, a_inode).is_some());

        fs::rename(a.join("inner"), b.join("inner")).unwrap();

        assert!(parent(&inner, a_inode).is_none());
        assert!(parent(&inner, b_inode).is_some());
    }
}
