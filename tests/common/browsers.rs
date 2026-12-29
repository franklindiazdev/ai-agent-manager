//! Small programs that stand for a browser in the tests of pages, and what is left of one.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use ai_agent_manager::pages::{Reader, Request};
use serde_json::Value;
use tempfile::TempDir;

use super::PATIENCE;
use super::pages::{reader, request};

pub const NO_TEXT_IN_BROWSER: &str = "This page has almost no text, also in the browser.";

/// A program of `tests/fixtures/pages`, with what a page does in it.
pub struct FakeBrowser {
    /// `chrome` or `obscura`.
    name: &'static str,
    tmp: TempDir,
}

impl FakeBrowser {
    /// `browser.py`, which stands for Chrome.
    pub fn new(page: &str) -> FakeBrowser {
        FakeBrowser::start("chrome", "browser.py", page)
    }

    /// `obscura.py`.
    pub fn obscura(page: &str) -> FakeBrowser {
        FakeBrowser::start("obscura", "obscura.py", page)
    }

    fn start(name: &'static str, program: &str, page: &str) -> FakeBrowser {
        let python = Command::new("python3").arg("--version").output();
        assert!(
            python.is_ok_and(|python| python.status.success()),
            "This test needs python3, which stands for the browser."
        );
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("home")).unwrap();
        let browser = FakeBrowser { name, tmp };
        fs::write(browser.file("page.py"), page).unwrap();
        // Nothing can start a file that is open for writing. A program that another test
        // starts at this moment would keep it open, if it were written here.
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pages");
        let installed = Command::new("install")
            .arg("--mode=755")
            .args([fixtures.join(program), browser.program()])
            .status();
        assert!(installed.unwrap().success());
        browser
    }

    /// One that shows this page.
    pub fn showing(page: &str) -> FakeBrowser {
        let browser = FakeBrowser::new("html = open(os.path.join(HERE, 'page.html')).read()");
        fs::write(browser.file("page.html"), page).unwrap();
        browser
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    pub fn program(&self) -> PathBuf {
        self.file(self.name)
    }

    pub fn request(&self, url: &str) -> Request {
        let program = |name| (self.name == name).then(|| self.program());
        Request {
            obscura: program("obscura"),
            chrome: program("chrome"),
            ..request(url)
        }
    }

    pub fn read_within(&self, time_limit: Duration, url: &str) -> anyhow::Result<String> {
        self.read_request(time_limit, &self.request(url))
    }

    pub fn read_request(&self, time_limit: Duration, request: &Request) -> anyhow::Result<String> {
        let reader = Reader {
            home: self.file("home"),
            ..reader(time_limit)
        };
        reader.read(request)
    }

    pub fn read(&self, url: &str) -> String {
        self.read_within(PATIENCE, url).unwrap()
    }

    pub fn problem(&self, url: &str) -> String {
        self.read_within(PATIENCE, url).unwrap_err().to_string()
    }

    pub fn was_started(&self) -> bool {
        self.file("arguments").exists()
    }

    /// Lines of JSON that the program has kept.
    pub fn kept(&self, name: &str) -> Vec<Value> {
        let lines = fs::read_to_string(self.file(name)).unwrap();
        let lines = lines
            .lines()
            .map(|line| serde_json::from_str(line).unwrap());
        lines.collect()
    }

    /// The parameters of all commands with this name.
    pub fn commands(&self, method: &str) -> Vec<Value> {
        let commands = self.kept("commands").into_iter();
        commands
            .filter(|command| command["method"] == method)
            .map(|command| command["params"].clone())
            .collect()
    }
}

/// Waits until a process has ended. One that nobody has asked for its exit code yet
/// counts as ended.
pub fn assert_ends(process: &Value) {
    let start = Instant::now();
    let stat = Path::new("/proc").join(process.to_string()).join("stat");
    while fs::read_to_string(&stat).is_ok_and(|stat| !stat.contains(") Z ")) {
        assert!(start.elapsed() < PATIENCE, "process {process} still runs");
        thread::sleep(Duration::from_millis(10));
    }
}

/// The arguments of a process that has `text` in them.
pub fn process_with(text: &str) -> Option<String> {
    let processes = fs::read_dir("/proc").unwrap();
    let mut arguments = processes.filter_map(|process| {
        // It can have ended meanwhile.
        let arguments = fs::read(process.unwrap().path().join("cmdline")).ok()?;
        Some(String::from_utf8_lossy(&arguments).into_owned())
    });
    arguments.find(|arguments| arguments.contains(text))
}
