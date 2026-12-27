use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::ptr::null_mut;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use ai_agent_manager::db::Db;
use rusqlite::Connection;
use tempfile::TempDir;

/// `ai-agent-manager init`. HOME and every path point inside `tmp`, so the real
/// home directory is never touched.
fn init_command(tmp: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ai-agent-manager"));
    command
        .arg("init")
        .env("HOME", tmp.path())
        .env("AGENT_MANAGER_DATA_DIR", data_dir(tmp))
        .env("AGENT_MANAGER_AGENTS_DIR", tmp.path().join("agents"))
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE");
    command
}

/// Runs `init` with `input` on stdin, which is a pipe.
fn init(tmp: &TempDir, input: &str) -> Output {
    let mut child = init_command(tmp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let written = child.stdin.take().unwrap().write_all(input.as_bytes());
    // It may refuse something without a look at the input.
    assert!(!written.is_err_and(|error| error.kind() != ErrorKind::BrokenPipe));
    child.wait_with_output().unwrap()
}

/// `init` in a pseudo-terminal, with someone who types at it.
struct Terminal {
    /// The end of the person: what is typed goes in, what is shown comes out.
    person: File,
    /// The end of the programs. Stays open, as a shell would keep it.
    programs: File,
    init: Child,
    shown: Vec<u8>,
    settings: Vec<u32>,
}

/// How `init` ended in a terminal.
struct Ended {
    status: ExitStatus,
    /// Everything that the terminal showed after the question for the token.
    shown: String,
    /// What the next program would read.
    left: String,
}

const ASKS_FOR_TOKEN: &str = "leave empty to add later): ";

impl Terminal {
    /// Answers the question for the password, and waits for the next one.
    fn new(tmp: &TempDir) -> Terminal {
        let (mut person, mut programs) = (0, 0);
        let (name, settings, size) = (null_mut(), null_mut(), null_mut());
        // SAFETY: the two numbers outlive the call, and the rest is optional.
        let opened = unsafe { libc::openpty(&mut person, &mut programs, name, settings, size) };
        assert_eq!(opened, 0);
        // SAFETY: just opened, and owned by nothing else.
        let (person, programs) =
            unsafe { (File::from_raw_fd(person), File::from_raw_fd(programs)) };
        // SAFETY: takes no pointers.
        unsafe { libc::fcntl(person.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };

        let take_terminal = || {
            // As a shell does. The tests may run with this signal ignored.
            // SAFETY: the default runs no code of this program.
            unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
            // SAFETY: system calls that take no pointers.
            match unsafe { (libc::setsid(), libc::ioctl(0, libc::TIOCSCTTY, 0)) } {
                (1.., 0) => Ok(()),
                _ => Err(io::Error::last_os_error()),
            }
        };
        let mut command = init_command(tmp);
        command
            .stdin(programs.try_clone().unwrap())
            .stdout(programs.try_clone().unwrap())
            .stderr(programs.try_clone().unwrap());
        // SAFETY: only makes system calls, which are allowed after a fork.
        unsafe { command.pre_exec(take_terminal) };
        let mut terminal = Terminal {
            settings: settings_of(&programs),
            person,
            programs,
            init: command.spawn().unwrap(),
            shown: Vec::new(),
        };
        terminal.wait_for("Password: ");
        // Its answer has no echo either, once the question has been there a moment.
        sleep(Duration::from_millis(100));
        terminal.type_in("correct horse\n");
        terminal.wait_for(ASKS_FOR_TOKEN);
        terminal
    }

    /// Terminals send a carriage return for Enter, and for line breaks in what
    /// is pasted.
    fn type_in(&mut self, text: &str) {
        let keys = text.replace('\n', "\r");
        self.person.write_all(keys.as_bytes()).unwrap();
    }

    fn look(&mut self) -> String {
        let mut buffer = [0; 4096];
        loop {
            match self.person.read(&mut buffer) {
                Ok(read) => self.shown.extend_from_slice(&buffer[..read]),
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => panic!("{error}"),
            }
        }
        String::from_utf8_lossy(&self.shown).into_owned()
    }

    fn wait_for(&mut self, text: &str) {
        let start = Instant::now();
        while !self.look().contains(text) {
            assert!(start.elapsed() < PATIENCE, "{}", self.look());
            sleep(Duration::from_millis(1));
        }
    }

    /// Waits for the end of `init`. The terminal must then be as it was before.
    fn end(&mut self) -> Ended {
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.init.try_wait().unwrap() {
                break status;
            }
            if start.elapsed() > PATIENCE {
                self.init.kill().unwrap();
                panic!("init did not end: {}", self.look());
            }
            sleep(Duration::from_millis(5));
        };
        assert_eq!(settings_of(&self.programs), self.settings);
        let shown = self.look();
        let (_, shown) = shown.split_once(ASKS_FOR_TOKEN).unwrap();
        Ended {
            status,
            shown: shown.to_owned(),
            left: self.left(),
        }
    }

    /// Reads without waiting for the end of a line, as a shell does.
    fn left(&mut self) -> String {
        let number = self.programs.as_raw_fd();
        let mut settings = termios(&self.programs);
        settings.c_lflag &= !libc::ICANON;
        settings.c_cc[libc::VMIN] = 0;
        settings.c_cc[libc::VTIME] = 2;
        // SAFETY: the settings outlive the call.
        assert_eq!(
            unsafe { libc::tcsetattr(number, libc::TCSANOW, &settings) },
            0
        );
        let mut left = String::new();
        self.programs.read_to_string(&mut left).unwrap();
        left
    }
}

/// Far more than anything here needs, so that a test fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(20);

fn termios(terminal: &File) -> libc::termios {
    // SAFETY: plain numbers, for which zeros are fine, and they outlive the call.
    unsafe {
        let mut settings = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(terminal.as_raw_fd(), &mut settings), 0);
        settings
    }
}

fn settings_of(terminal: &File) -> Vec<u32> {
    let settings = termios(terminal);
    let mut all = vec![
        settings.c_iflag,
        settings.c_oflag,
        settings.c_cflag,
        settings.c_lflag,
    ];
    all.extend(settings.c_cc.map(u32::from));
    all
}

fn data_dir(tmp: &TempDir) -> PathBuf {
    tmp.path().join("data")
}

fn mode(path: impl AsRef<Path>) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn count(db: &Db, sql: &'static str) -> i64 {
    db.call(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
        .await
        .unwrap()
}

#[tokio::test]
async fn init_creates_private_files() {
    let tmp = TempDir::new().unwrap();
    let dir = data_dir(&tmp);
    // A data directory that already exists with wider permissions is tightened.
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_success(&init(&tmp, "correct horse\ntok-123\n"));

    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(dir.join("manager.db")), 0o600);
    assert_eq!(mode(dir.join("claude-token")), 0o600);
    assert_eq!(
        std::fs::read_to_string(dir.join("claude-token")).unwrap(),
        "tok-123"
    );

    // The WAL files exist only while the database is open.
    let db = Db::open(&dir.join("manager.db")).unwrap();
    db.call(|c| Ok(c.execute("INSERT INTO settings (key, value) VALUES ('k', 'v')", [])?))
        .await
        .unwrap();
    assert_eq!(mode(dir.join("manager.db-wal")), 0o600);
    assert_eq!(mode(dir.join("manager.db-shm")), 0o600);

    let hash: String = db
        .call(|c| {
            Ok(c.query_row(
                "SELECT value FROM settings WHERE key = 'password_hash'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(hash.starts_with("$argon2id$"), "{hash}");
}

#[tokio::test]
async fn init_refuses_short_password() {
    let tmp = TempDir::new().unwrap();

    let output = init(&tmp, "short\n\n");

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("at least 10 characters"), "{stderr}");
    assert!(!data_dir(&tmp).exists());
}

#[test]
fn init_refuses_a_broken_token_before_it_changes_anything() {
    // On a pipe, everything after the first line is the token.
    let broken = [
        "tok-first\ntok-second\n",
        "tok-first tok-second\n",
        "tok-first\ttok-second",
    ];
    let refused = |tmp: &TempDir, token: &str| {
        let output = init(tmp, &format!("another password\n{token}"));
        assert_eq!(output.status.code(), Some(1), "{token:?}");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(stderr.contains("line break"), "{stderr}");
        assert!(!stderr.contains("tok-"), "{stderr}");
    };
    for token in broken {
        let tmp = TempDir::new().unwrap();
        refused(&tmp, token);
        assert!(!data_dir(&tmp).exists());
    }

    let tmp = TempDir::new().unwrap();
    assert_success(&init(&tmp, "correct horse\ntok-123\n"));
    let files = || {
        ["manager.db", "claude-token"].map(|name| std::fs::read(data_dir(&tmp).join(name)).unwrap())
    };
    let before = files();
    for token in broken {
        refused(&tmp, token);
    }
    assert!(files() == before, "something was changed");
}

/// Takes the place of an app that is running with this data folder.
fn running(tmp: &TempDir) -> File {
    let lock = File::create(data_dir(tmp).join("manager.lock")).unwrap();
    lock.try_lock().unwrap();
    lock
}

#[test]
fn init_works_next_to_a_running_app() {
    let tmp = TempDir::new().unwrap();
    assert_success(&init(&tmp, "correct horse\ntok-123\n"));
    let _app = running(&tmp);

    assert_success(&init(&tmp, "another password\ntok-456\n"));

    let token = std::fs::read_to_string(data_dir(&tmp).join("claude-token"));
    assert_eq!(token.unwrap(), "tok-456");
}

#[test]
fn init_does_not_change_the_database_under_a_running_older_app() {
    let tmp = TempDir::new().unwrap();
    assert_success(&init(&tmp, "correct horse\ntok-123\n"));
    let database = data_dir(&tmp).join("manager.db");
    // The older app has it open.
    let older = Connection::open(&database).unwrap();
    older
        .execute_batch(
            "DROP TABLE access;
             DROP TABLE steps;
             DROP TABLE files;
             DROP TABLE removed_contents;
             DROP TABLE ssh_servers;
             DROP TABLE ssh_keys;
             DROP TABLE removed_agents;
             DROP INDEX messages_of_conversation;
             ALTER TABLE conversations DROP COLUMN title;
             PRAGMA user_version = 2;",
        )
        .unwrap();
    let state = || {
        let hash = "SELECT value FROM settings WHERE key = 'password_hash'";
        let hash: String = older.query_row(hash, [], |row| row.get(0)).unwrap();
        let version: i64 = older
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        let token = std::fs::read_to_string(data_dir(&tmp).join("claude-token")).unwrap();
        let copies = data_dir(&tmp).join("backups").exists();
        (hash, version, token, copies)
    };
    let before = state();
    let app = running(&tmp);

    let refused = init(&tmp, "another password\ntok-456\n");

    assert_eq!(refused.status.code(), Some(1));
    let error = String::from_utf8_lossy(&refused.stderr);
    let expected = "Error: AI Agent Manager is running. Stop it first, because this version has to \
                    change the database.\n";
    assert_eq!(error, expected);
    assert_eq!(state(), before);

    drop(app);
    assert_success(&init(&tmp, "another password\ntok-456\n"));
    let (hash, version, token, copies) = state();
    assert!(hash != before.0 && version > 2);
    assert_eq!((&*token, copies), ("tok-456", true));
}

/// Parts of a paste, each with the pause in milliseconds before it.
type Paste = &'static [(u64, &'static str)];

#[test]
fn init_on_a_terminal_refuses_a_token_with_a_line_break() {
    let pastes: [Paste; 7] = [
        &[(0, "alpha-111\nomega-222\n")],
        // The second line only ends when Enter is pressed.
        &[(0, "alpha-111\nomega-222"), (700, "\n")],
        // Nobody presses Enter.
        &[(0, "alpha-111\nomega-222")],
        // It comes in several parts.
        &[(0, "alpha"), (50, "-111\n"), (50, "omega"), (50, "-222\n")],
        &[(0, "alpha-111\n"), (50, "omega-222\nalpha\n")],
        // It begins with the line break, or has two.
        &[(0, "\nalpha-111\n")],
        &[(0, "alpha-111\n\nomega-222\n")],
    ];
    let set_up = &TempDir::new().unwrap();
    assert_success(&init(set_up, "correct horse\ntok-123\n"));
    let files = || {
        ["manager.db", "claude-token"]
            .map(|name| std::fs::read(data_dir(set_up).join(name)).unwrap())
    };
    let before = files();

    let refused = |tmp: &TempDir, paste: Paste| {
        let mut terminal = Terminal::new(tmp);
        for (pause, part) in paste {
            sleep(Duration::from_millis(*pause));
            terminal.type_in(part);
        }
        let ended = terminal.end();
        // The whole text, so not a character of the token was shown.
        assert_eq!(
            ended.shown,
            "\r\nError: the Claude token has a space, a line break or a control character \
             inside: paste it as one line\r\n",
            "{paste:?}"
        );
        assert_eq!(ended.left, "", "{paste:?}");
        assert_eq!(ended.status.code(), Some(1), "{paste:?}");
    };
    // At the same time, because there is some waiting in each.
    std::thread::scope(|scope| {
        for paste in pastes {
            scope.spawn(move || {
                let new = TempDir::new().unwrap();
                refused(&new, paste);
                assert!(!data_dir(&new).exists(), "{paste:?}");
            });
            scope.spawn(move || refused(set_up, paste));
        }
    });
    assert!(files() == before, "something was changed");
}

#[test]
fn init_on_a_terminal_takes_a_token_in_one_line_or_none() {
    let tmp = TempDir::new().unwrap();
    let token = || std::fs::read_to_string(data_dir(&tmp).join("claude-token"));
    let answer = |text: &str| {
        let mut terminal = Terminal::new(&tmp);
        terminal.type_in(text);
        let ended = terminal.end();
        assert!(ended.status.success(), "{}", ended.shown);
        assert!(
            ended.shown.starts_with("\r\nReady. Data is in "),
            "{}",
            ended.shown
        );
        assert_eq!(ended.left, "");
    };

    answer("\n");
    assert_eq!(token().unwrap_err().kind(), ErrorKind::NotFound);

    // As long as a real one, with a mistake that is corrected.
    let long = "alpha-111-".repeat(11);
    answer(&format!("{long}x\x7f\n"));
    assert_eq!(token().unwrap(), long);

    // An empty answer keeps the stored token.
    answer("\n");
    assert_eq!(token().unwrap(), long);
}

/// A paste can come at any moment after the question. Even a very short echo
/// between two steps could show some of it.
#[test]
fn init_on_a_terminal_is_silent_from_the_question_to_the_end() {
    for _ in 0..5 {
        let tmp = TempDir::new().unwrap();
        let mut terminal = Terminal::new(&tmp);
        let watched = terminal.programs.try_clone().unwrap();
        // The watcher stops when this is dropped, also by a failure.
        let running = Arc::new(());
        let watch = Arc::downgrade(&running);
        let watcher = std::thread::spawn(move || {
            let mut changes = 0;
            let mut echo = true;
            while watch.strong_count() > 0 {
                let now = termios(&watched).c_lflag & libc::ECHO != 0;
                changes += u32::from(now != echo);
                echo = now;
            }
            changes
        });
        // The question is there, so the watcher sees no echo from its start.
        sleep(Duration::from_millis(50));
        terminal.type_in("alpha-111\nomega-222\n");
        terminal.end();
        drop(running);
        // Off when it began to watch, and on again at the end.
        assert_eq!(watcher.join().unwrap(), 2);
    }
}

#[test]
fn ctrl_c_at_the_question_for_the_token_ends_init() {
    let tmp = TempDir::new().unwrap();
    let mut terminal = Terminal::new(&tmp);
    terminal.type_in("alpha-111\x03");

    // This also checks that the terminal is as it was before.
    let ended = terminal.end();

    assert_eq!(ended.status.signal(), Some(libc::SIGINT));
    assert!(!ended.shown.contains("alpha"), "{}", ended.shown);
    assert_eq!(ended.left, "");
    assert!(!data_dir(&tmp).exists());
}

#[tokio::test]
async fn init_twice_keeps_agents() {
    let tmp = TempDir::new().unwrap();
    let dir = data_dir(&tmp);
    assert_success(&init(&tmp, "correct horse\ntok-123\n"));
    let db = Db::open(&dir.join("manager.db")).unwrap();
    db.call(|c| {
        Ok(c.execute(
            "INSERT INTO agents (id, name, role_text, role_hash, state, created_at)
             VALUES ('a1', 'webmaster', 'role', 'hash', 'active', '2026-12-24T00:00:00Z')",
            [],
        )?)
    })
    .await
    .unwrap();

    // An empty token line keeps the stored token.
    assert_success(&init(&tmp, "another password\n\n"));

    assert_eq!(count(&db, "SELECT count(*) FROM agents").await, 1);
    assert_eq!(
        std::fs::read_to_string(dir.join("claude-token")).unwrap(),
        "tok-123"
    );
}

#[test]
fn migrations_run_twice_without_error() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("manager.db");
    Db::open(&path).unwrap();
    Db::open(&path).unwrap();
}

/// What an older program does with the database of a newer one.
#[tokio::test]
async fn a_database_of_a_newer_version_is_refused_and_not_touched() {
    let tmp = TempDir::new().unwrap();
    let dir = data_dir(&tmp);
    assert_success(&init(&tmp, "correct horse\ntok-123\n"));
    let database = dir.join("manager.db");
    let newer = rusqlite::Connection::open(&database).unwrap();
    newer.pragma_update(None, "user_version", 999).unwrap();
    // As after a kill: the newest changes are only in the second file.
    let kept = rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
    newer.set_db_config(kept, true).unwrap();
    drop(newer);
    let content = || {
        ["manager.db", "manager.db-wal", "claude-token"]
            .map(|name| std::fs::read(dir.join(name)).unwrap())
    };
    let before = content();
    assert!(!before[1].is_empty());

    let refused = |output: Output| {
        assert_eq!(output.status.code(), Some(1));
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("newer version"), "{error}");
        assert!(error.contains(dir.to_str().unwrap()), "{error}");
        assert!(content() == before, "something was changed");
        assert!(!dir.join("backups").exists());
    };
    // `timeout`, because one that is not refused would run on.
    let serve = Command::new("timeout")
        .args(["20", env!("CARGO_BIN_EXE_ai-agent-manager"), "serve"])
        .env("HOME", tmp.path())
        .env("AGENT_MANAGER_DATA_DIR", &dir)
        .env("AGENT_MANAGER_AGENTS_DIR", tmp.path().join("agents"))
        .env("XDG_RUNTIME_DIR", tmp.path())
        .env("AGENT_MANAGER_PORT", "0")
        .env("AGENT_MANAGER_TPM", tmp.path().join("no-tpm"))
        .output();
    refused(serve.unwrap());
    refused(init(&tmp, "another password\ntok-456\n"));
}
