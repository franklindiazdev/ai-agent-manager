//! What a command may use at most: the scope of systemd that holds it, the
//! measuring of space, and the reason if a limit has ended it.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::mem::MaybeUninit;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, ensure};
use tokio::process::Command;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep, sleep_until};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::size::measure;
use crate::access::Checked;
use crate::sandbox::system_program;
use crate::sandbox::watch::{SCOPE_PREFIX, kill_scope, scope_of};
use crate::words::{self, quoted};

const GIGABYTE: u64 = 1024 * 1024 * 1024;
const MAX_HOME: u64 = 5 * GIGABYTE;
const MAX_FILE: u64 = 5 * GIGABYTE;
const MIN_FREE_SPACE: u64 = 2 * GIGABYTE;
const MIN_FREE_FILES: u64 = 100_000;
const MAX_MEMORY: u64 = 4 * GIGABYTE;
/// Of a program that reads a page or a document. Enough for the browser, and several
/// agents can read pages at the same time.
pub(crate) const MAX_READER_MEMORY: u64 = 2 * GIGABYTE;

/// How long a sandbox may need until its program starts, without what `start_time`
/// adds.
pub(super) const START_TIME: Duration = Duration::from_secs(10);
/// For each folder and file that is mounted. Bubblewrap reads the list of all mounts
/// again for each one, so with their number, the time for one grows, too. With the most
/// that it can take, about 3000, it was 7 ms on a busy computer.
const TIME_FOR_A_MOUNT: Duration = Duration::from_millis(20);
/// How much longer than its time limit a scope exists, unless the start alone may take
/// so long. By then, the app has ended the command, unless it hangs or something keeps
/// it from doing that.
const EXTRA_TIME: Duration = Duration::from_secs(30);
/// How long the end of everything in a scope may take, and how often to look.
const END_TIME: Duration = Duration::from_secs(2);
const LOOK_AGAIN: Duration = Duration::from_millis(5);
const FREE_SPACE_EVERY: Duration = Duration::from_secs(1);
/// How long the home may be measured after the end of a command, also if its time is up.
const LAST_LOOK_TIME: Duration = Duration::from_secs(5);

/// What a command may use besides time. The app itself uses only the default. Tests
/// have smaller ones.
#[derive(Clone, Debug)]
pub struct Limits {
    /// In bytes, as all sizes here.
    pub memory: u64,
    pub processes: u32,
    /// Of the agent. Above that, a command ends as soon as the home has grown.
    pub home: u64,
    pub file: u64,
    /// What must stay free on every disk that the command can write to.
    pub free_space: u64,
    /// For how many more files and folders each of these disks must have room, or for a
    /// twentieth of all that it can have, if that is less.
    pub free_files: u64,
    /// How often the home is measured.
    pub home_every: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        // SAFETY: only returns numbers. A negative one is an error.
        let (pages, size) = unsafe {
            (
                libc::sysconf(libc::_SC_PHYS_PAGES),
                libc::sysconf(libc::_SC_PAGESIZE),
            )
        };
        let memory = u64::try_from(pages.saturating_mul(size)).unwrap_or(MAX_MEMORY);
        Limits {
            memory: MAX_MEMORY.min(memory / 4),
            processes: 512,
            home: MAX_HOME,
            file: MAX_FILE,
            free_space: MIN_FREE_SPACE,
            free_files: MIN_FREE_FILES,
            home_every: Duration::from_secs(10),
        }
    }
}

/// The limit that has ended a command. `Home` can also be found right after its end, and
/// then it counts more than `Time`: the next command has to know it. At the limit of
/// processes, the system only refuses to start more.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Limit {
    /// With the time that the command had.
    Time(Duration),
    Memory,
    Home,
    Disk,
    FileSize,
}

/// About a command, for the agent and the operator. For a page, `tools::answer` has other
/// words.
impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Limit::Time(time) => {
                let time = words::time(*time);
                write!(f, "The command was ended because its time ({time}) was up.")
            }
            Limit::Memory => f.write_str(
                "The command needed more memory than it may use, so the system ended it or a part \
                 of it.",
            ),
            Limit::Home => write!(
                f,
                "The home folder of the agent has grown and is over its limit of {} GB. While that \
                 is so, commands that add to it are ended. Delete something there first.",
                MAX_HOME / GIGABYTE
            ),
            Limit::Disk => write!(
                f,
                "A command cannot run while a disk that it can write to has less than {} GB of \
                 free space, or hardly any room for more files.",
                MIN_FREE_SPACE / GIGABYTE
            ),
            Limit::FileSize => write!(
                f,
                "The command was ended because a file would have become larger than {} GB.",
                MAX_FILE / GIGABYTE
            ),
        }
    }
}

/// A scope of systemd for one command. It limits memory and processes, and is a
/// second way to end everything: a program that has left its group is still in it.
/// It also ends by itself some time after the command should have.
pub(super) struct Scope {
    name: String,
    /// Known once the scope is there.
    folder: Option<PathBuf>,
}

impl Scope {
    pub(super) fn new() -> Scope {
        let id = Uuid::new_v4().simple();
        Scope {
            name: format!("{SCOPE_PREFIX}{id}.scope"),
            folder: None,
        }
    }

    /// The command that starts a program in this scope. The program and its
    /// arguments are to be added. systemd-run becomes that program, so process id,
    /// group and open files stay the same.
    pub(super) fn command(
        &self,
        limits: &Limits,
        time_limit: Duration,
        start_time: Duration,
    ) -> anyhow::Result<Command> {
        // Always those of the account, and not what the environment says.
        // SAFETY: geteuid only returns a number and cannot fail.
        let runtime_dir = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
        let bus = runtime_dir.join("bus");
        ensure!(
            bus.exists(),
            "the user services of systemd do not run for this account (there is no {})",
            bus.display()
        );
        let mut address = OsString::from("unix:path=");
        address.push(&bus);

        let mut command = Command::new(system_program("systemd-run"));
        command
            .args(["--user", "--scope", "--quiet", "--collect"])
            .arg(format!("--unit={}", self.name))
            // Otherwise it has all arguments, and the journal keeps them.
            .arg("--description=A command of an agent");
        let time = time_in_scope(time_limit, start_time).as_secs();
        for property in [
            &*format!("MemoryMax={}", limits.memory),
            "MemorySwapMax=0",
            &format!("TasksMax={}", limits.processes),
            "CPUWeight=20",
            // Otherwise systemd ends all of it when memory runs out, and with it the
            // watcher that tells the reason.
            "OOMPolicy=continue",
            &format!("RuntimeMaxSec={time}"),
            // For that, because a program can ignore the usual one.
            "KillSignal=SIGKILL",
        ] {
            command.args(["-p", property]);
        }
        command
            .arg("--")
            .env_clear()
            .env("XDG_RUNTIME_DIR", runtime_dir)
            .env("DBUS_SESSION_BUS_ADDRESS", address);
        Ok(command)
    }

    /// Finds the folder of the scope through a process that is in it. Does nothing
    /// if it is known, or if the process is not there yet.
    pub(super) fn find(&mut self, process: Option<u32>) {
        if let (None, Some(process)) = (&self.folder, process) {
            let folder = scope_of(&process.to_string());
            self.folder = folder.filter(|folder| folder.ends_with(&self.name));
        }
    }

    /// Ends everything that is in the scope. Fine if it does not exist any more.
    pub(super) fn kill(&self) {
        if let Some(folder) = &self.folder
            && let Err(error) = kill_scope(folder)
            // The second one while it is being removed.
            && error.kind() != ErrorKind::NotFound
            && error.raw_os_error() != Some(libc::ENODEV)
        {
            eprintln!("cannot end {}: {error}", folder.display());
        }
    }

    /// Waits until nothing is in the scope any more, but not longer than two
    /// seconds.
    pub(super) async fn is_over(&self) {
        let Some(folder) = &self.folder else {
            return;
        };
        let events = folder.join("cgroup.events");
        let start = Instant::now();
        // Without the file, systemd has removed the scope.
        while fs::read_to_string(&events).is_ok_and(|events| events.contains("populated 1")) {
            if start.elapsed() > END_TIME {
                eprintln!("something is left in {}", folder.display());
                return;
            }
            sleep(LOOK_AGAIN).await;
        }
    }
}

/// The disks that a command can write to, and the home of its agent.
pub(super) struct Space {
    disks: Arc<Vec<File>>,
    home: PathBuf,
    /// The most that the home may have: its limit, or what it had before the command, so
    /// that the agent can still delete.
    most: u64,
    /// Whether the home was not measured as a whole when that was last tried.
    is_unsure: AtomicBool,
}

impl Space {
    /// Measures the home, so it is not for an async thread. `stop` ends that early.
    pub(super) fn new(
        home: &Path,
        folders: &[Checked],
        limits: &Limits,
        stop: &CancellationToken,
    ) -> anyhow::Result<Space> {
        let mut disks = Vec::new();
        let mut known = HashSet::new();
        let changed = folders.iter().filter(|folder| folder.change);
        for path in changed.map(|folder| &*folder.path).chain([home]) {
            let failed = || format!("cannot open {}", quoted(path.display()));
            let mut options = OpenOptions::new();
            let options = options.read(true).custom_flags(libc::O_PATH);
            let folder = options.open(path).with_context(failed)?;
            if known.insert(folder.metadata().with_context(failed)?.dev()) {
                disks.push(folder);
            }
        }
        // All of it also when it is over its limit. Once the command runs, nobody could
        // tell for sure how much it was.
        let before = measure(home, u64::MAX, stop)
            .with_context(|| format!("cannot measure {}", home.display()))?;
        Ok(Space {
            disks: Arc::new(disks),
            home: home.to_owned(),
            most: before.bytes.max(limits.home),
            is_unsure: AtomicBool::new(false),
        })
    }

    /// Whether every disk has enough room. Asks the disks, so it is not for an async
    /// thread.
    pub(super) fn has_free(&self, limits: &Limits) -> bool {
        has_free(&self.disks, limits)
    }

    /// Returns when there is too little free space, or when the home has become too
    /// large.
    pub(super) async fn used_up(&self, limits: &Limits) -> Limit {
        // A measurement may take long, and ends with this.
        let stop = CancellationToken::new();
        let _stops_when_dropped = stop.clone().drop_guard();
        let disk = async {
            loop {
                sleep(FREE_SPACE_EVERY).await;
                let (disks, limits) = (self.disks.clone(), limits.clone());
                if let Ok(false) = spawn_blocking(move || has_free(&disks, &limits)).await {
                    return Limit::Disk;
                }
            }
        };
        let home = async {
            loop {
                sleep(self.pause(limits)).await;
                if self.is_home_too_large(&stop).await {
                    return Limit::Home;
                }
            }
        };
        tokio::select! {
            limit = disk => limit,
            limit = home => limit,
        }
    }

    /// How long to wait until the home is measured again.
    fn pause(&self, limits: &Limits) -> Duration {
        match self.is_unsure.load(Ordering::Relaxed) {
            true => limits.home_every / 2,
            false => limits.home_every,
        }
    }

    /// Measures the home. `stop` ends that early.
    async fn is_home_too_large(&self, stop: &CancellationToken) -> bool {
        // Also if this never gets to its end.
        self.is_unsure.store(true, Ordering::Relaxed);
        let (home, most, stop) = (self.home.clone(), self.most, stop.clone());
        let measured = spawn_blocking(move || measure(&home, most, &stop)).await;
        match measured.map_err(io::Error::other).flatten() {
            Ok(size) => {
                self.is_unsure.store(!size.is_whole, Ordering::Relaxed);
                size.bytes > self.most
            }
            Err(error) => {
                eprintln!("cannot measure {}: {error}", self.home.display());
                false
            }
        }
    }

    /// Whether the home has become too large, and nobody could tell while the command
    /// ran, because it changed too much of it. For after its end, when nothing moves any
    /// more. Gives up with `stop`, and at `end`, but not before `LAST_LOOK_TIME` is over.
    pub(super) async fn has_grown_unseen(&self, end: Instant, stop: &CancellationToken) -> bool {
        if !self.is_unsure.load(Ordering::Relaxed) {
            return false;
        }
        let end = end.max(Instant::now() + LAST_LOOK_TIME);
        let stop = stop.child_token();
        let _stops_when_dropped = stop.clone().drop_guard();
        tokio::select! {
            biased;
            () = stop.cancelled() => false,
            () = sleep_until(end) => false,
            is_too_large = self.is_home_too_large(&stop) => is_too_large,
        }
    }
}

fn time_in_scope(time_limit: Duration, start_time: Duration) -> Duration {
    time_limit + EXTRA_TIME.max(2 * start_time)
}

/// How long the sandbox with these arguments of Bubblewrap may need until its program
/// starts.
pub(super) fn start_time(arguments: &[OsString]) -> Duration {
    let is_mount = |argument: &&OsString| *argument == "--bind" || *argument == "--ro-bind";
    let mounts = arguments.iter().filter(is_mount).count();
    START_TIME + TIME_FOR_A_MOUNT * u32::try_from(mounts).unwrap_or(u32::MAX)
}

/// A disk that gives no answer, such as one that was taken out, cannot be filled either.
fn has_free(disks: &[File], limits: &Limits) -> bool {
    let has_room = |disk| data(disk).is_none_or(|data| has_room(&data, limits));
    disks.iter().all(has_room)
}

/// Whether so many bytes fit on the disk of this folder, if so much is to stay free after
/// that. Asks the disk, so it is not for an async thread.
pub(crate) fn has_room_for(bytes: u64, folder: &Path, free_space: u64) -> bool {
    let limits = Limits {
        free_space: free_space.saturating_add(bytes),
        ..Limits::default()
    };
    File::open(folder).map_or(true, |folder| has_free(&[folder], &limits))
}

/// What a disk says about itself.
fn data(disk: &File) -> Option<libc::statvfs> {
    let mut data = MaybeUninit::uninit();
    // SAFETY: the file is open, and the call fills the whole structure or fails.
    unsafe {
        match libc::fstatvfs(disk.as_raw_fd(), data.as_mut_ptr()) {
            0 => Some(data.assume_init()),
            _ => None,
        }
    }
}

fn has_room(disk: &libc::statvfs, limits: &Limits) -> bool {
    // Some have no fixed number of files, and say that it is 0. Others always say the
    // same small number, such as the shared folders of VirtualBox.
    let files = limits.free_files.min(disk.f_files / 20);
    disk.f_favail >= files && disk.f_bavail.saturating_mul(disk.f_frsize) >= limits.free_space
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;

    use tempfile::TempDir;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::time::{advance, pause, resume, timeout};

    use super::*;

    /// Usually a signal to the group is enough. This is for a program that has kept
    /// itself out of that.
    #[tokio::test]
    async fn a_scope_ends_everything_in_it() {
        let limits = Limits {
            memory: 100 * 1024 * 1024,
            processes: 20,
            ..Limits::default()
        };
        let mut scope = Scope::new();
        let forever = "setsid bash -c 'echo $$; while :; do sleep 1; done' & wait";
        let second = Duration::from_secs(1);
        let mut command = scope.command(&limits, second, second).unwrap();
        command
            .args(["/usr/bin/bash", "-c", forever])
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        let mut program = command.spawn().unwrap();
        let mut lines = BufReader::new(program.stdout.take().unwrap()).lines();
        let other = lines.next_line().await.unwrap().unwrap();
        let is_there = || Path::new("/proc").join(&other).join("cwd").exists();
        assert!(is_there());

        scope.find(program.id());
        scope.kill();
        scope.is_over().await;

        assert!(!is_there());
        assert!(!program.wait().await.unwrap().success());
    }

    #[test]
    fn a_disk_without_enough_space_is_found() {
        let tmp = TempDir::new().unwrap();
        let stop = CancellationToken::new();
        let space = Space::new(tmp.path(), &[], &Limits::default(), &stop).unwrap();
        let limits = |free_space, free_files| Limits {
            free_space,
            free_files,
            ..Limits::default()
        };
        assert!(space.has_free(&limits(1, 1)));
        assert!(!space.has_free(&limits(u64::MAX, 1)));

        let mut disk = data(&space.disks[0]).unwrap();
        for (all, free, has_enough) in [
            (10_000_000, 100, true),
            (10_000_000, 99, false),
            // Less than that is much for a small one.
            (1000, 50, true),
            (1000, 49, false),
            // Those that do not count them.
            (1024, 1024, true),
            (0, 0, true),
        ] {
            (disk.f_files, disk.f_favail) = (all, free);
            let has_room = has_room(&disk, &limits(1, 100));
            assert_eq!(has_room, has_enough, "{free} of {all}");
        }
    }

    #[test]
    fn what_is_to_be_saved_counts_as_used() {
        let tmp = TempDir::new().unwrap();
        let disk = data(&File::open(tmp.path()).unwrap()).unwrap();
        let free = disk.f_bavail * disk.f_frsize;
        // Others use this disk, too.
        assert!(has_room_for(free / 4, tmp.path(), free / 4));
        assert!(!has_room_for(free, tmp.path(), free));
        assert!(!has_room_for(1, tmp.path(), u64::MAX));
    }

    #[test]
    fn many_mounts_have_more_time() {
        let arguments = |mounts| {
            let mount = ["--bind", "/a", "/a", "--ro-bind", "/a/b", "/a/b"];
            let arguments = ["bwrap", "--unshare-all"].into_iter();
            let arguments = arguments.chain((0..mounts).flat_map(|_| mount));
            arguments.map(OsString::from).collect::<Vec<_>>()
        };

        assert_eq!(start_time(&arguments(0)), START_TIME);
        assert_eq!(
            start_time(&arguments(400)),
            START_TIME + 800 * TIME_FOR_A_MOUNT
        );
        // The scope must not end before the command has had its time.
        let minute = Duration::from_secs(60);
        assert_eq!(time_in_scope(minute, START_TIME), minute + EXTRA_TIME);
        assert_eq!(time_in_scope(minute, minute), 3 * minute);
    }

    /// Only then: usually that would be time for nothing.
    #[tokio::test]
    async fn a_home_that_could_not_be_measured_is_measured_at_the_end() {
        let home = TempDir::new().unwrap();
        // So many that a timer is faster, and only all of them are too much.
        for n in 0..3000 {
            fs::write(home.path().join(n.to_string()), "x").unwrap();
        }
        let stop = CancellationToken::new();
        let before = measure(home.path(), u64::MAX, &stop).unwrap().bytes;
        let limits = Limits {
            home: before + (1 << 20),
            ..Limits::default()
        };
        let space = Space::new(home.path(), &[], &limits, &stop).unwrap();
        let grow = || fs::write(home.path().join("file"), vec![b'x'; 2 << 20]).unwrap();
        let later = Instant::now() + Duration::from_secs(60);
        assert_eq!(space.pause(&limits), limits.home_every);

        // It changes until somebody has noticed.
        let is_over = Arc::new(AtomicBool::new(false));
        let changes = {
            let (is_over, folder) = (is_over.clone(), home.path().join("folder"));
            spawn_blocking(move || {
                while !is_over.load(Ordering::Relaxed) {
                    fs::create_dir(&folder).unwrap();
                    fs::remove_dir(&folder).unwrap();
                }
            })
        };
        while !space.is_unsure.load(Ordering::Relaxed) {
            assert!(!space.is_home_too_large(&stop).await);
            assert!(Instant::now() < later);
        }
        is_over.store(true, Ordering::Relaxed);
        changes.await.unwrap();
        assert!(space.pause(&limits) < limits.home_every);

        grow();
        let stopped = CancellationToken::new();
        stopped.cancel();
        assert!(!space.has_grown_unseen(later, &stopped).await);
        // When the time of the command is up, there are still a few seconds, but no more.
        pause();
        let looking = space.has_grown_unseen(Instant::now(), &stop);
        // The clock of timers counts in whole milliseconds.
        let time = LAST_LOOK_TIME + Duration::from_millis(1);
        let (has_grown, ()) = tokio::join!(looking, advance(time));
        assert!(!has_grown);
        resume();
        assert!(space.has_grown_unseen(Instant::now(), &stop).await);

        fs::remove_file(home.path().join("file")).unwrap();
        while space.is_unsure.load(Ordering::Relaxed) {
            assert!(!space.is_home_too_large(&stop).await);
            assert!(Instant::now() < later);
        }
        grow();
        assert!(!space.has_grown_unseen(later, &stop).await);

        // A measurement that the end has interrupted says nothing.
        let interrupted = timeout(Duration::ZERO, space.is_home_too_large(&stop));
        assert!(interrupted.await.is_err());
        assert!(space.has_grown_unseen(later, &stop).await);
    }
}
