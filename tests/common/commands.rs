//! What the tests of commands need: an agent with a working folder, and a look at the
//! processes of this computer.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ai_agent_manager::access::{Checked, Repo};
use ai_agent_manager::commands::{Finished, Job, Limits, Program, home, run};
use ai_agent_manager::config::Config;
use tempfile::TempDir;
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::PATIENCE;

pub const ID: &str = "an-agent";
/// The end of everything may take this long.
pub const END: Duration = Duration::from_secs(2);
pub const MEGABYTE: u64 = 1024 * 1024;

/// An agent with a working folder, and an app with everything in a temporary
/// folder.
pub struct Agent {
    pub config: Config,
    pub id: String,
    pub work_dir: PathBuf,
    /// Where all of this is.
    pub root: PathBuf,
    /// Nothing if somebody else removes it.
    _tmp: Option<TempDir>,
}

impl Agent {
    pub fn new() -> Agent {
        Agent::with_work_dir("Work")
    }

    pub fn with_work_dir(name: &str) -> Agent {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("home").join(name)).unwrap();
        Agent {
            work_dir: root.join("home").join(name),
            _tmp: Some(tmp),
            ..Agent::of(&root, ID)
        }
    }

    /// An agent of an app that has its folders here.
    pub fn of(root: &Path, id: &str) -> Agent {
        let work_dir = root.join("home/Work");
        fs::create_dir_all(&work_dir).unwrap();
        Agent {
            config: config(root),
            id: id.to_owned(),
            work_dir,
            root: root.to_owned(),
            _tmp: None,
        }
    }

    /// A command in the working folder, without internet and without a key for SSH.
    pub fn job(&self, command: &str) -> Job {
        Job {
            agent_id: self.id.clone(),
            program: Program::Shell(command.to_owned()),
            folders: vec![checked(&self.work_dir, true)],
            view: None,
            gate: None,
            ssh: None,
            time_limit: PATIENCE,
            limits: limits(),
        }
    }

    pub async fn run(&self, command: &str) -> Finished {
        self.finish(self.job(command)).await
    }

    pub async fn finish(&self, job: Job) -> Finished {
        let finished = run(&self.config, job, &CancellationToken::new()).await;
        let finished = finished.unwrap();
        assert!(!finished.stopped, "{finished:?}");
        finished
    }

    /// Why a command does not start.
    pub async fn refusal(&self, job: Job) -> String {
        let finished = run(&self.config, job, &CancellationToken::new()).await;
        format!("{:#}", finished.expect_err("it started"))
    }

    pub fn home(&self) -> PathBuf {
        home(&self.config, &self.id)
    }

    /// Waits until a command has made a file in the working folder.
    pub async fn wait_for(&self, name: &str) {
        let start = Instant::now();
        while !self.work_dir.join(name).exists() {
            assert!(start.elapsed() < PATIENCE, "there is no {name}");
            sleep(Duration::from_millis(5)).await;
        }
    }
}

pub fn config(root: &Path) -> Config {
    Config {
        home_dir: root.join("home"),
        home_link: None,
        path_dirs: Vec::new(),
        data_dir: root.join("data"),
        agents_dir: root.join("agents"),
        runtime_dir: root.join("run"),
        claude_bin: root.join("claude"),
        self_bin: env!("CARGO_BIN_EXE_ai-agent-manager").into(),
        tpm: PathBuf::new(),
        obscura_bin: None,
        stealth: false,
        port: 0,
        allowed_hosts: Vec::new(),
    }
}

/// Small enough that a command that goes wrong does not hurt this computer.
pub fn limits() -> Limits {
    Limits {
        memory: 512 * MEGABYTE,
        processes: 100,
        ..Limits::default()
    }
}

/// A folder as `access::usable_folders` returns it, without repositories.
pub fn checked(path: &Path, change: bool) -> Checked {
    let data = fs::symlink_metadata(path).unwrap();
    Checked {
        path: path.to_owned(),
        change,
        device: data.dev(),
        inode: data.ino(),
        repos: Vec::new(),
    }
}

pub fn repo(path: PathBuf) -> Repo {
    let inode = fs::symlink_metadata(&path).unwrap().ino();
    Repo { path, inode }
}

pub fn marker() -> String {
    format!("marker-{}", Uuid::new_v4().simple())
}

/// Every process on this computer that has `marker` in its arguments.
pub fn processes(marker: &str) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    for entry in fs::read_dir("/proc").unwrap() {
        let folder = entry.unwrap().path();
        // Not a process, or one that has just ended.
        let Ok(arguments) = fs::read(folder.join("cmdline")) else {
            continue;
        };
        let arguments = String::from_utf8_lossy(&arguments).replace('\0', " ");
        if arguments.contains(marker) {
            found.push((folder, arguments));
        }
    }
    found
}

/// The folder of the scope that a command with `marker` runs in.
pub fn scope(marker: &str) -> PathBuf {
    let (process, _) = &processes(marker)[0];
    let group = fs::read_to_string(process.join("cgroup")).unwrap();
    let path = group.trim_end().strip_prefix("0::/").unwrap();
    let scope = Path::new("/sys/fs/cgroup").join(path);
    let name = scope.file_name().unwrap().to_str().unwrap();
    assert!(
        name.starts_with("ai-agent-manager-") && name.ends_with(".scope"),
        "{name}"
    );
    scope
}

/// Two seconds are the limit of the plan. Longer means that something stays.
pub async fn assert_none_left(marker: &str) {
    let start = Instant::now();
    while let Some(left) = processes(marker).first() {
        assert!(start.elapsed() < END, "{left:?}");
        sleep(Duration::from_millis(10)).await;
    }
}

/// Waits until something is gone, which may take as long as the end.
pub async fn assert_goes(what: &str, is_there: impl Fn() -> bool) {
    let start = Instant::now();
    while is_there() {
        assert!(start.elapsed() < END, "{what} stayed");
        sleep(Duration::from_millis(10)).await;
    }
}

pub fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}
