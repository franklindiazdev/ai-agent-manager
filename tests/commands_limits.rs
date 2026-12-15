//! Commands of agents in their sandbox: how much they may use. `tests/commands.rs`
//! says what these tests need.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

use ai_agent_manager::commands::{self, Finished, Job, Limit, Limits, run};
use tokio::process::Command;
use tokio::time::{Instant, pause, resume, sleep, sleep_until};
use tokio_util::sync::CancellationToken;

use common::PATIENCE;
use common::commands::{Agent, MEGABYTE, assert_none_left, marker, processes};

mod common;

/// Runs `command` next to a process that would stay, and expects that this limit
/// ends both.
async fn assert_ends_at(limit: Limit, command: &str, change: impl FnOnce(&mut Job)) -> Finished {
    let agent = Agent::new();
    let marker = marker();
    let forever = format!("bash -c 'while :; do sleep 1; done' {marker}");
    let mut job = agent.job(&format!("{forever} &\necho begun\n{command}"));
    change(&mut job);
    let start = Instant::now();

    let finished = agent.finish(job).await;

    assert_eq!(finished.limit, Some(limit), "{finished:?}");
    assert!(finished.output.starts_with("begun\n"), "{finished:?}");
    // Long before the usual time limit of these tests.
    assert!(start.elapsed() < PATIENCE / 2, "{:?}", start.elapsed());
    assert_none_left(&marker).await;
    finished
}

#[tokio::test]
async fn each_limit_ends_the_command_and_is_named() {
    let second = Duration::from_secs(1);
    let time = assert_ends_at(Limit::Time(second), "sleep 60", |job| {
        job.time_limit = second;
    });
    let memory = assert_ends_at(Limit::Memory, "python3 -c 'bytearray(300 << 20)'", |job| {
        job.limits.memory = 100 * MEGABYTE;
    });
    let home = "head -c 3M /dev/zero > ~/file; sleep 60";
    let home = assert_ends_at(Limit::Home, home, |job| {
        job.limits.home = MEGABYTE;
        job.limits.home_every = Duration::from_millis(100);
    });
    let endless = assert_ends_at(Limit::Time(second), "exec yes", |job| {
        job.time_limit = second;
    });
    let file = assert_ends_at(Limit::FileSize, "head -c 3M /dev/zero > file", |job| {
        job.limits.file = MEGABYTE;
    });

    let (time, endless, memory, home, file) = tokio::join!(time, endless, memory, home, file);

    // These were ended by the app.
    for finished in [time, endless, home] {
        assert_eq!(finished.exit_code, None);
        assert!(finished.output.chars().count() < 30_100);
    }
    assert_eq!(memory.exit_code, Some(128 + 9));
    assert_eq!(file.exit_code, Some(128 + 25));
}

/// Files in memory belong to no process. The parts of the app next to the program
/// must not be what the system ends for them, because then nobody could tell.
#[tokio::test]
async fn memory_that_no_process_holds_ends_only_the_program() {
    let fill = "head -c 300M /dev/zero > /dev/shm/file\necho after\nexit 5";

    let finished = assert_ends_at(Limit::Memory, fill, |job| {
        job.limits.memory = 100 * MEGABYTE;
    })
    .await;

    // Bash, or only `head`, depending on what the system chooses.
    let code = finished.exit_code;
    assert!([Some(5), Some(128 + 9)].contains(&code), "{finished:?}");
}

#[test]
fn a_limit_is_a_sentence() {
    for limit in [
        Limit::Time(Duration::from_secs(120)),
        Limit::Memory,
        Limit::Home,
        Limit::Disk,
        Limit::FileSize,
    ] {
        let text = limit.to_string();
        assert!(text.len() > 20 && text.ends_with('.'), "{text}");
    }
    let time = "The command was ended because its time (2 minutes) was up.";
    assert_eq!(Limit::Time(Duration::from_secs(120)).to_string(), time);
}

#[test]
fn the_usual_limits_are_those_of_the_design() {
    let limits = Limits::default();

    let gigabyte = 1024 * MEGABYTE;
    assert!((100 * MEGABYTE..=4 * gigabyte).contains(&limits.memory));
    assert_eq!(limits.processes, 512);
    assert_eq!((limits.home, limits.file), (5 * gigabyte, 5 * gigabyte));
    assert_eq!(
        (limits.free_space, limits.free_files),
        (2 * gigabyte, 100_000)
    );
    assert_eq!(limits.home_every, Duration::from_secs(10));
}

/// Otherwise it could never make room.
#[tokio::test]
async fn an_agent_with_a_full_home_can_still_delete() {
    let agent = Agent::new();
    agent.run("head -c 3M /dev/zero > ~/file").await;
    let mut job = agent.job("sleep 0.5; rm ~/file; echo gone");
    job.limits.home = MEGABYTE;
    job.limits.home_every = Duration::from_millis(50);

    let finished = agent.finish(job).await;

    assert_eq!((&*finished.output, finished.limit), ("gone\n", None));
}

/// Whether folders take space where the tests are. On some disks they do not.
fn folders_take_space(agent: &Agent) -> bool {
    fs::metadata(&agent.work_dir).unwrap().blocks() > 0
}

#[tokio::test]
async fn folders_count_for_the_home() {
    let folders = "mkdir -p ~/{1..20}/{1..50}; sleep 60";
    if !folders_take_space(&Agent::new()) {
        return;
    }

    let ended = assert_ends_at(Limit::Home, folders, |job| {
        job.limits.home = MEGABYTE;
        job.limits.home_every = Duration::from_millis(100);
        job.time_limit = Duration::from_secs(5);
    });

    ended.await;
}

/// A job that fills the home while these processes change it. They go on until the
/// command ends, and this is long before its time is up.
fn changing(agent: &Agent, change: &str, fill: &str) -> Job {
    let mut job = agent.job(&format!(
        "cd ~; rm -f spare; python3 - <<'END' &
import os, itertools
{change}
END
while ! [ -e ready ]; do sleep 0.05; done
touch \"$OLDPWD/ready\"
{fill}"
    ));
    job.limits.home = 2 * MEGABYTE;
    job.limits.home_every = Duration::from_millis(500);
    job.time_limit = Duration::from_secs(8);
    job
}

/// 16 processes that make and remove folders.
const COME_AND_GO: &str = "
for n in range(4):
    os.fork()
busy = f'busy-{os.getpid()}'
for n in itertools.count():
    os.makedirs(f'{busy}/a/b')
    for folder in [f'{busy}/a/b', f'{busy}/a', busy]:
        os.rmdir(folder)
    if n == 100:
        open('ready', 'w').close()";

/// 40 folders that four processes move back and forth.
const BACK_AND_FORTH: &str = "
for n in range(40):
    os.makedirs(f'a/{n}/inner')
os.mkdir('b')
first = 10 * (2 * (os.fork() > 0) + (os.fork() > 0))
for n in itertools.count():
    for start, end in ['ab', 'ba']:
        for folder in range(first, first + 10):
            os.rename(f'{start}/{folder}', f'{end}/{folder}')
    if n == 100:
        open('ready', 'w').close()";

/// Also if it was over its limit before.
#[tokio::test]
async fn a_home_in_which_folders_come_and_go_keeps_its_limit() {
    let agent = Agent::new();
    // The other file has room for the folders.
    let before = "head -c 3M /dev/zero > ~/file; head -c 1M /dev/zero > ~/spare";
    agent.run(before).await;
    let grow = "while :; do head -c 100K /dev/zero >> file; sleep 0.05; done";

    let (finished, sizes) =
        tokio::join!(agent.finish(changing(&agent, COME_AND_GO, grow)), async {
            agent.wait_for("ready").await;
            let size = || commands::home_size(&agent.config, &agent.id, &CancellationToken::new());
            (0..20).map(|_| size()).collect::<Vec<_>>()
        });

    assert_eq!(finished.limit, Some(Limit::Home), "{finished:?}");
    // What the operator sees meanwhile.
    for size in sizes {
        assert!(
            size.as_ref().is_ok_and(|size| *size >= 3 * MEGABYTE),
            "{size:?}"
        );
    }
}

#[tokio::test]
async fn a_home_in_which_folders_move_keeps_its_limit() {
    let agent = Agent::new();
    let fill = "for n in {1..40}; do mkdir z$n; head -c 100K /dev/zero > z$n/file; done; sleep 60";

    let finished = agent.finish(changing(&agent, BACK_AND_FORTH, fill)).await;

    assert_eq!(finished.limit, Some(Limit::Home), "{finished:?}");
}

/// The home changes until the end of the command, and has so many folders that it always
/// does so while it is measured. So nobody can say how large it is while the command runs.
#[tokio::test]
async fn a_home_that_became_too_large_at_the_end_is_noticed() {
    let agent = Agent::new();
    agent.run("mkdir -p ~/{1..100}/{1..50}").await;
    let fill = "sleep 1; fallocate -l 200M file; echo done";
    let mut job = changing(&agent, COME_AND_GO, fill);
    job.limits.home = 100 * MEGABYTE;
    job.limits.home_every = Duration::from_millis(100);

    let finished = agent.finish(job).await;

    assert_eq!(finished.limit, Some(Limit::Home), "{finished:?}");
}

/// It is measured after 100 s, while folders come and go in it, and would be again after
/// 150 s. The clock of this test only goes on when the app has nothing to do, so this is
/// also the order on a slow computer.
#[tokio::test]
async fn a_home_that_became_too_large_before_the_time_was_up_is_noticed() {
    let agent = Agent::new();
    agent.run("mkdir -p ~/{1..100}/{1..50}").await;
    let mut job = changing(&agent, COME_AND_GO, "sleep 60");
    job.limits.home = 100 * MEGABYTE;
    job.limits.home_every = Duration::from_secs(100);
    let time_limit = Duration::from_secs(130);
    job.time_limit = time_limit;
    let start = Instant::now();

    let (finished, ()) = tokio::join!(agent.finish(job), async {
        agent.wait_for("ready").await;
        pause();
        // The clock has waited for the end of the measurement.
        sleep_until(start + Duration::from_secs(120)).await;
        // It must not go on while this runs, so nothing here waits for it with `await`.
        let mut grow = std::process::Command::new("fallocate");
        let grow = grow.args(["-l", "200M"]).arg(agent.home().join("file"));
        assert!(grow.status().unwrap().success());
        // The program began a little later, so its time is not up yet. The end of its
        // processes needs the real clock.
        sleep_until(start + time_limit).await;
        resume();
    });

    assert_eq!(finished.limit, Some(Limit::Home), "{finished:?}");
    // Nothing else ended it, and it did not run longer for that.
    let expected = time_limit..time_limit + Duration::from_secs(2);
    assert!(expected.contains(&finished.duration), "{finished:?}");
    assert!(start.elapsed() < time_limit + PATIENCE / 2);
}

/// Measuring them takes a while. Nobody has to wait for that.
#[tokio::test]
async fn a_home_with_very_many_folders_can_be_used_and_emptied() {
    let agent = Agent::new();
    let many = "mkdir ~/many; cd ~/many; for a in {1..100}; do mkdir -p $a/{1..100}; done";
    assert_eq!(agent.run(many).await.exit_code, Some(0));
    let above = agent.home().parent().unwrap().to_owned();
    let is_in_use = || fs::File::open(&above).unwrap().try_lock().is_err();

    let start = Instant::now();
    commands::home_size(&agent.config, &agent.id, &CancellationToken::new()).unwrap();
    let whole = start.elapsed();

    // Stop while it is measured before the command.
    let stop = CancellationToken::new();
    let mut running = Box::pin(run(&agent.config, agent.job("touch ran"), &stop));
    tokio::select! {
        finished = &mut running => panic!("{finished:?}"),
        () = async {
            while !is_in_use() {
                sleep(Duration::from_millis(1)).await;
            }
        } => {}
    }
    let start = Instant::now();
    stop.cancel();
    assert!(running.await.unwrap().stopped);
    let stopped = start.elapsed();
    assert!(stopped < whole / 2, "{stopped:?} of {whole:?}");
    assert!(!is_in_use());
    assert!(!agent.work_dir.join("ran").exists());

    if folders_take_space(&agent) {
        // It is over its limit. A command can start, but not add to it.
        let mut job = agent.job("while :; do head -c 1M /dev/zero >> ~/file; sleep 0.1; done");
        job.limits.home = MEGABYTE;
        job.limits.home_every = Duration::from_millis(50);
        let finished = agent.finish(job).await;
        assert_eq!(finished.limit, Some(Limit::Home));
        // It can make room.
        let mut job = agent.job("rm -r ~/many/{1..50} && echo gone");
        job.limits.home = MEGABYTE;
        job.limits.home_every = Duration::from_millis(10);
        let finished = agent.finish(job).await;
        assert_eq!((&*finished.output, finished.limit), ("gone\n", None));
    }

    assert!(commands::empty_home(&agent.config, &agent.id).unwrap());
    assert!(!agent.home().exists());
}

#[tokio::test]
async fn without_free_space_nothing_starts_or_goes_on() {
    let agent = Agent::new();
    let mut job = agent.job("touch ran");
    job.limits.free_space = u64::MAX;
    let refusal = agent.refusal(job).await;
    assert!(refusal.contains(&Limit::Disk.to_string()), "{refusal}");
    assert!(!agent.work_dir.join("ran").exists());

    // Takes 3 GB for a moment, without writing them. That is far more than others
    // on this computer use or free in the same second.
    let mut disk = Command::new("df");
    let disk = disk.args(["--output=avail", "--block-size=1"]);
    let free = disk.arg(&agent.work_dir).output().await.unwrap();
    let free = String::from_utf8(free.stdout).unwrap();
    let free: u64 = free.lines().nth(1).unwrap().trim().parse().unwrap();
    for place in ["~", "."] {
        let mut job = agent.job(&format!("fallocate -l 3G {place}/file; sleep 60"));
        job.limits.free_space = free - 1536 * MEGABYTE;

        let finished = agent.finish(job).await;

        assert_eq!(finished.limit, Some(Limit::Disk), "{place}: {finished:?}");
        for folder in [&agent.home(), &agent.work_dir] {
            let _ = fs::remove_file(folder.join("file"));
        }
    }
}

#[tokio::test]
async fn a_command_that_starts_processes_without_end_does_not_hurt() {
    let agent = Agent::new();
    let marker = marker();
    let mut job = agent.job(&format!(
        "python3 - {marker} <<'END'
import os, time
while True:
    try:
        os.fork()
    except OSError:
        open('refused', 'w').close()
        time.sleep(0.05)
END"
    ));
    job.limits.processes = 40;
    job.time_limit = Duration::from_secs(2);
    let start = Instant::now();

    let (finished, most) = tokio::join!(agent.finish(job), async {
        agent.wait_for("refused").await;
        processes(&marker).len()
    });

    let limit = Limit::Time(Duration::from_secs(2));
    assert_eq!(finished.limit, Some(limit), "{finished:?}");
    assert!((10..=40).contains(&most), "{most}");
    assert!(start.elapsed() < PATIENCE / 2);
    assert_none_left(&marker).await;
}
