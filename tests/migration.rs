use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ai_agent_manager::access;
use ai_agent_manager::api::App;
use ai_agent_manager::chat::{self, Chats};
use ai_agent_manager::config::Config;
use ai_agent_manager::db::Db;
use ai_agent_manager::events::Events;
use ai_agent_manager::notes;
use ai_agent_manager::section::Section;
use ai_agent_manager::tools::Queues;
use rusqlite::Connection;
use rusqlite::config::DbConfig;
use serde_json::{Value, json};
use tempfile::TempDir;

/// A data folder of the first version, with an agent, its notes and a conversation.
/// The newest changes are only in the second file, as after a kill.
fn first_version() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let c = Connection::open(database(&tmp)).unwrap();
    c.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))
        .unwrap();
    c.execute_batch(include_str!("../src/migrations/001.sql"))
        .unwrap();
    c.pragma_update(None, "user_version", 1).unwrap();
    c.execute_batch(
        "INSERT INTO settings VALUES ('password_hash', 'none');
         INSERT INTO agents VALUES ('a1', 'helper', 'role', 'hash', 'active', '2026-12-24T00:00:00Z');
         INSERT INTO conversations VALUES ('c1', 'a1', NULL, '2026-12-24T00:00:00Z');
         INSERT INTO messages VALUES
             ('m1', 'c1', 'operator', 'Hello', 'done', NULL, NULL, NULL, '2026-12-24T00:00:00Z');",
    )
    .unwrap();
    for i in 0..60 {
        c.execute(
            "INSERT INTO notes VALUES (?1, 'a1', ?2, ?3, ?4, ?5)",
            (
                // In another order than the notes.
                format!("{:02}", i * 7 % 60),
                if i % 2 == 0 { "agent" } else { "operator" },
                body(i),
                i % 4 == 0,
                // Many in the same second, where only the hidden row id has the order.
                format!("2026-12-24T00:00:{:02}Z", i / 20),
            ),
        )
        .unwrap();
    }
    // Such as after a note that somebody has removed by hand.
    c.execute("DELETE FROM notes WHERE id = '07'", []).unwrap();
    c.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .unwrap();
    drop(c);
    assert!(tmp.path().join("manager.db-wal").metadata().unwrap().len() > 0);
    tmp
}

fn body(i: usize) -> String {
    format!("Note {i} é. ").repeat([1, 30, 300][i % 3])
}

fn database(tmp: &TempDir) -> PathBuf {
    tmp.path().join("manager.db")
}

fn copy(tmp: &TempDir) -> PathBuf {
    tmp.path().join("backups/before-002.db")
}

/// A data folder of the version with the marks for notes, which has not had the
/// titles yet.
fn second_version() -> TempDir {
    let tmp = first_version();
    let c = Connection::open(database(&tmp)).unwrap();
    c.execute_batch(include_str!("../src/migrations/002.sql"))
        .unwrap();
    c.pragma_update(None, "user_version", 2).unwrap();
    tmp
}

/// A data folder of the version before agents could be allowed anything.
fn third_version() -> TempDir {
    let tmp = second_version();
    let c = Connection::open(database(&tmp)).unwrap();
    c.execute_batch(include_str!("../src/migrations/003.sql"))
        .unwrap();
    c.pragma_update(None, "user_version", 3).unwrap();
    c.execute_batch(
        "INSERT INTO agents VALUES
             ('a2', 'old', 'role 2', 'hash 2', 'archived', '2026-12-24T00:00:01Z');
         UPDATE conversations SET title = 'Greeting';
         INSERT INTO messages VALUES
             ('m2', 'c1', 'agent', 'Hi', 'done', NULL, 0.01, 900, '2026-12-24T00:00:02Z');",
    )
    .unwrap();
    tmp
}

/// A data folder of the version before General, with two agents that have notes. What
/// the first one may use was decided, and of the other one nothing.
fn fourth_version() -> TempDir {
    let tmp = third_version();
    let c = Connection::open(database(&tmp)).unwrap();
    c.execute_batch(include_str!("../src/migrations/004.sql"))
        .unwrap();
    c.pragma_update(None, "user_version", 4).unwrap();
    c.execute_batch(
        r#"INSERT INTO access VALUES
               ('a1', 1, 'sites', '["example.com"]', '/home/me/Shop', '[]',
                '{"/home/me/Shop":[{"path":"/home/me/Shop/.git","inode":7}]}');
           INSERT INTO notes VALUES
               ('z', 'a2', 'agent', 'One.', '2026-12-24T00:00:02Z', 'outdated', 'agent',
                '2026-12-25T00:00:00Z'),
               ('b', 'a1', 'operator', 'Two.', '2026-12-24T00:00:02Z', NULL, NULL, NULL),
               ('y', 'a2', 'operator', 'Three.', '2026-12-24T00:00:02Z', 'outdated', 'agent',
                '2026-12-25T00:00:01Z'),
               ('a', 'a2', 'agent', 'Four.', '2026-12-24T00:00:02Z', 'wrong', 'operator',
                '2026-12-25T00:00:02Z'),
               ('x', 'a2', 'operator', 'Five.', '2026-12-24T00:00:02Z', NULL, NULL, NULL);"#,
    )
    .unwrap();
    tmp
}

/// A data folder of the version before SSH, with a step of a reply.
fn fifth_version() -> TempDir {
    let tmp = fourth_version();
    let c = Connection::open(database(&tmp)).unwrap();
    c.execute_batch(include_str!("../src/migrations/005.sql"))
        .unwrap();
    c.pragma_update(None, "user_version", 5).unwrap();
    c.execute_batch(
        "INSERT INTO steps (id, message_id, kind, place, input, state, created_at)
             VALUES ('s1', 'm1', 'command', 0, 'ls', 'done', '2026-12-26T00:00:00Z');",
    )
    .unwrap();
    tmp
}

/// A data folder of the version before agents could be deleted. An archived agent has
/// something in General and in its own section.
fn sixth_version() -> TempDir {
    let tmp = fifth_version();
    let c = Connection::open(database(&tmp)).unwrap();
    c.execute_batch(include_str!("../src/migrations/006.sql"))
        .unwrap();
    c.pragma_update(None, "user_version", 6).unwrap();
    c.execute_batch(
        "INSERT INTO notes VALUES
             ('n2', NULL, 'agent', 'a2', 'Seven.', '2026-12-24T00:00:02Z', NULL, NULL, NULL),
             ('n1', NULL, 'operator', NULL, 'Eight.', '2026-12-24T00:00:02Z', 'wrong', 'operator',
              '2026-12-25T00:00:03Z');
         INSERT INTO files VALUES
             ('f2', NULL, 'Plan.md', 'plan.md', 'c2', 'text', 4, 0, 'agent', 'a2',
              '2026-12-26T00:00:00.000Z', NULL, NULL),
             ('f1', 'a2', 'scan.pdf', 'scan.pdf', 'c1', 'pdf', 9, 0, 'operator', NULL,
              '2026-12-26T00:00:00.001Z', 'failed', 'It is damaged.'),
             ('f3', 'a1', 'key', 'key', 'c3', 'other', 7, 1, 'agent', 'a1',
              '2026-12-26T00:00:00.002Z', NULL, NULL);",
    )
    .unwrap();
    tmp
}

fn number(path: &Path, sql: &str) -> i64 {
    let c = Connection::open(path).unwrap();
    c.query_row(sql, [], |row| row.get(0)).unwrap()
}

/// What a database of the first version has.
fn assert_first_version(path: &Path) {
    assert_eq!(number(path, "PRAGMA user_version"), 1);
    assert_eq!(number(path, "SELECT count(*) FROM notes"), 59);
    assert_eq!(number(path, "SELECT sum(marked_wrong) FROM notes"), 15);
    assert_eq!(number(path, "SELECT count(*) FROM messages"), 1);
}

fn app(db: Db, tmp: &TempDir) -> App {
    App {
        config: Arc::new(Config {
            data_dir: tmp.path().to_owned(),
            home_dir: tmp.path().join("home"),
            home_link: None,
            path_dirs: Vec::new(),
            agents_dir: tmp.path().join("agents"),
            runtime_dir: tmp.path().join("run"),
            claude_bin: tmp.path().join("claude-bin"),
            self_bin: env!("CARGO_BIN_EXE_ai-agent-manager").into(),
            tpm: PathBuf::new(),
            obscura_bin: None,
            stealth: false,
            port: 0,
            allowed_hosts: Vec::new(),
        }),
        db,
        events: Events::default(),
        chats: Chats::default(),
        queues: Queues::default(),
        no_commands: Default::default(),
    }
}

async fn list(app: &App, agent_id: &str) -> Vec<Value> {
    let section = Section::Agent(agent_id.to_owned());
    let notes = notes::list(app, &section, None, 200).await.unwrap();
    let notes = notes.iter().map(serde_json::to_value);
    notes.collect::<Result<_, _>>().unwrap()
}

#[tokio::test]
async fn notes_from_the_first_version_keep_their_text_order_and_mark() {
    let tmp = first_version();

    let db = Db::open(&database(&tmp)).unwrap();

    let notes = list(&app(db, &tmp), "a1").await;
    let left: Vec<usize> = (0..60).rev().filter(|i| *i != 1).collect();
    assert_eq!(notes.len(), left.len());
    for (note, i) in notes.iter().zip(left) {
        let wrong = i % 4 == 0;
        let by_agent = i % 2 == 0;
        let expected = json!({
            "id": format!("{:02}", i * 7 % 60),
            "author": if by_agent { "agent" } else { "operator" },
            "author_id": by_agent.then_some("a1"),
            "author_name": by_agent.then_some("helper"),
            "body": body(i),
            "mark": wrong.then_some("wrong"),
            "marked_by": wrong.then_some("operator"),
            // Nobody has written down when.
            "marked_at": null,
            "created_at": format!("2026-12-24T00:00:{:02}Z", i / 20),
        });
        assert_eq!(*note, expected);
    }
    let messages = "SELECT count(*) FROM messages WHERE body = 'Hello'";
    assert_eq!(number(&database(&tmp), messages), 1);
}

#[tokio::test]
async fn conversations_from_the_first_version_keep_their_messages_and_have_no_title() {
    for tmp in [first_version(), second_version()] {
        let app = app(Db::open(&database(&tmp)).unwrap(), &tmp);

        let conversations = chat::list(&app, "a1").await.unwrap();
        let expected = json!([{
            "id": "c1",
            "created_at": "2026-12-24T00:00:00Z",
            "title": null,
            "preview": "Hello",
        }]);
        assert_eq!(serde_json::to_value(conversations).unwrap(), expected);
        let messages = chat::messages(&app, "c1").await.unwrap();
        let messages: Vec<_> = messages.iter().map(|m| (&*m.id, &*m.body)).collect();
        assert_eq!(messages, [("m1", "Hello")]);
    }
}

#[test]
fn a_database_from_002_is_copied_to_before_003() {
    let tmp = second_version();

    drop(Db::open(&database(&tmp)).unwrap());

    let copies: Vec<_> = std::fs::read_dir(tmp.path().join("backups"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(copies, ["before-003.db"]);
    let copy = tmp.path().join("backups/before-003.db");
    assert_eq!(number(&copy, "PRAGMA user_version"), 2);
    let marked = "SELECT count(*) FROM notes WHERE mark = 'wrong'";
    for path in [&copy, &database(&tmp)] {
        assert_eq!(number(path, marked), 15);
        assert_eq!(number(path, "SELECT count(*) FROM messages"), 1);
    }
    let titles = "SELECT count(*) FROM pragma_table_info('conversations') WHERE name = 'title'";
    assert_eq!(number(&copy, titles), 0);
    assert_eq!(number(&database(&tmp), titles), 1);
}

/// What all versions have from the third one on, in the order of the rows.
fn content(path: &Path) -> Vec<String> {
    let c = Connection::open(path).unwrap();
    let mut rows = Vec::new();
    let notes = "id, agent_id, author, body, created_at, mark, marked_by, marked_at";
    for (table, columns) in [
        ("settings", "*"),
        ("agents", "*"),
        ("notes", notes),
        ("conversations", "*"),
        ("messages", "*"),
    ] {
        let mut all = c
            .prepare(&format!(
                "SELECT rowid, {columns} FROM {table} ORDER BY rowid"
            ))
            .unwrap();
        let columns = all.column_count();
        let found = all.query_map([], |row| {
            let values = (0..columns).map(|i| Ok(format!("{:?}", row.get_ref(i)?)));
            values.collect::<rusqlite::Result<Vec<_>>>()
        });
        rows.extend(
            found
                .unwrap()
                .map(|row| format!("{table}: {:?}", row.unwrap())),
        );
    }
    rows
}

#[tokio::test]
async fn an_agent_from_before_the_update_may_use_nothing() {
    let tmp = third_version();
    let before = content(&database(&tmp));
    assert_eq!(before.len(), 1 + 2 + 59 + 1 + 2);

    let app = app(Db::open(&database(&tmp)).unwrap(), &tmp);

    assert_eq!(content(&database(&tmp)), before);
    assert_eq!(number(&database(&tmp), "PRAGMA user_version"), 7);
    for (id, work_dir) in [("a1", "home/Agents/helper"), ("a2", "home/Agents/old")] {
        let access = access::get(&app, id).await.unwrap();
        let expected = json!({
            "commands": false,
            "internet": "none",
            "sites": [],
            "work_dir": tmp.path().join(work_dir),
            "folders": [],
            "general": false,
        });
        assert_eq!(serde_json::to_value(access).unwrap(), expected);
    }
    let copy = tmp.path().join("backups/before-004.db");
    assert_eq!(number(&copy, "PRAGMA user_version"), 3);
    assert_eq!(content(&copy), before);
}

#[tokio::test]
async fn notes_keep_their_order_marks_and_authors() {
    let tmp = fourth_version();
    let before = content(&database(&tmp));

    let app = app(Db::open(&database(&tmp)).unwrap(), &tmp);

    assert_eq!(content(&database(&tmp)), before);
    let copy = tmp.path().join("backups/before-005.db");
    assert_eq!(number(&copy, "PRAGMA user_version"), 4);
    assert_eq!(content(&copy), before);
    let note = |id: &str, by_agent: bool, body: &str, mark: Option<[&str; 3]>| {
        json!({
            "id": id,
            "author": if by_agent { "agent" } else { "operator" },
            // The name of an archived agent, too.
            "author_id": by_agent.then_some("a2"),
            "author_name": by_agent.then_some("old"),
            "body": body,
            "mark": mark.map(|[mark, _, _]| mark),
            "marked_by": mark.map(|[_, by, _]| by),
            "marked_at": mark.map(|[_, _, at]| at),
            "created_at": "2026-12-24T00:00:02Z",
        })
    };
    // All of the same second, newest first.
    let expected = [
        note("x", false, "Five.", None),
        note(
            "a",
            true,
            "Four.",
            Some(["wrong", "operator", "2026-12-25T00:00:02Z"]),
        ),
        note(
            "y",
            false,
            "Three.",
            Some(["outdated", "agent", "2026-12-25T00:00:01Z"]),
        ),
        note(
            "z",
            true,
            "One.",
            Some(["outdated", "agent", "2026-12-25T00:00:00Z"]),
        ),
    ];
    assert_eq!(list(&app, "a2").await, expected);
    let first = list(&app, "a1").await;
    assert_eq!(first.len(), 60);
    // The next one is newer than all others, also in the same second.
    assert_eq!(first[0]["id"], "b");
    let section = Section::Agent("a1".to_owned());
    let new = notes::add(&app, &section, "Six.").await.unwrap();
    let same_second = "UPDATE notes SET created_at = '2026-12-24T00:00:02Z'";
    let change = app.db.call(move |c| Ok(c.execute(same_second, [])?));
    change.await.unwrap();
    assert_eq!(list(&app, "a1").await[0]["id"], new.id);
}

/// The update has copied it, which must not leave its text behind.
#[tokio::test]
async fn a_note_from_before_the_update_can_be_deleted_for_good() {
    let tmp = fourth_version();
    let app = app(Db::open(&database(&tmp)).unwrap(), &tmp);
    let is_in_the_files = |text: &str| {
        ["manager.db", "manager.db-wal", "manager.db-shm"]
            .iter()
            .any(|name| {
                let content = std::fs::read(tmp.path().join(name)).unwrap();
                let mut parts = content.windows(text.len());
                parts.any(|part| part == text.as_bytes())
            })
    };

    // Of each length.
    for i in 3..6 {
        let text = format!("Note {i} é.");
        assert!(is_in_the_files(&text));
        let id = format!("{:02}", i * 7 % 60);
        notes::delete(&app, &id).await.unwrap();
        assert!(!is_in_the_files(&text), "{i}");
    }
}

#[tokio::test]
async fn after_the_update_no_agent_may_add_to_general() {
    let tmp = fourth_version();

    let app = app(Db::open(&database(&tmp)).unwrap(), &tmp);

    let allowed = access::get(&app, "a1").await.unwrap();
    let expected = json!({
        "commands": true,
        "internet": "sites",
        "sites": ["example.com"],
        "work_dir": "/home/me/Shop",
        "folders": [],
        "general": false,
    });
    assert_eq!(serde_json::to_value(&allowed).unwrap(), expected);
    let repos = &allowed.repos[Path::new("/home/me/Shop")];
    assert_eq!((repos.len(), repos[0].inode), (1, 7));
    // Nothing was ever decided for this one.
    assert!(!access::get(&app, "a2").await.unwrap().general);
}

#[test]
fn a_step_from_before_the_update_has_used_no_key() {
    let tmp = fifth_version();

    drop(Db::open(&database(&tmp)).unwrap());

    assert_eq!(number(&database(&tmp), "PRAGMA user_version"), 7);
    let unused = "SELECT count(*) FROM steps WHERE id = 's1' AND ssh = '[]'";
    assert_eq!(number(&database(&tmp), unused), 1);
    let copy = tmp.path().join("backups/before-006.db");
    assert_eq!(number(&copy, "PRAGMA user_version"), 5);
}

/// The tables are built again for the authors that are deleted.
#[test]
fn notes_and_files_stay_the_same_once_agents_can_be_deleted() {
    let tmp = sixth_version();
    let rows = |path: &Path| {
        let c = Connection::open(path).unwrap();
        let mut rows: Vec<String> = Vec::new();
        for (table, columns) in [
            (
                "notes",
                "id, agent_id, author, author_id, body, created_at, mark, marked_by, marked_at",
            ),
            (
                "files",
                "id, agent_id, name, name_key, content_id, kind, size, secret, author, author_id, \
                 saved_at, converted, problem",
            ),
        ] {
            let columns: Vec<String> = columns
                .split(", ")
                .map(|it| format!("quote({it})"))
                .collect();
            let sql = format!(
                "SELECT rowid || ' ' || {} FROM {table} ORDER BY rowid",
                columns.join(" || ' ' || ")
            );
            let mut statement = c.prepare(&sql).unwrap();
            let found = statement.query_map([], |row| row.get(0)).unwrap();
            rows.extend(found.map(Result::unwrap));
        }
        rows
    };
    let before = rows(&database(&tmp));
    assert_eq!(before.len(), 69);

    drop(Db::open(&database(&tmp)).unwrap());

    assert_eq!(rows(&database(&tmp)), before);
    let indexes = "SELECT count(*) FROM sqlite_schema
                   WHERE name IN ('notes_of_section', 'files_by_name') AND type = 'index'";
    assert_eq!(number(&database(&tmp), indexes), 2);
    let copy = tmp.path().join("backups/before-007.db");
    assert_eq!(number(&copy, "PRAGMA user_version"), 6);
    assert_eq!(rows(&copy), before);
}

#[test]
fn a_database_is_copied_before_it_is_changed() {
    let tmp = first_version();
    let backups = tmp.path().join("backups");
    std::fs::create_dir(&backups).unwrap();
    // Of an earlier try. After it, the first version went on with the database.
    std::fs::write(copy(&tmp), "older").unwrap();
    // Left by a copy that was interrupted.
    std::fs::write(backups.join("manager.partial"), "half").unwrap();

    drop(Db::open(&database(&tmp)).unwrap());

    assert_first_version(&copy(&tmp));
    // Of the whole way, there is only this one.
    assert!(!backups.join("before-003.db").exists());
    let mode = std::fs::metadata(copy(&tmp)).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(!backups.join("manager.partial").exists());

    // Only once: the next start has nothing to change.
    let written = std::fs::read(copy(&tmp)).unwrap();
    drop(Db::open(&database(&tmp)).unwrap());
    assert!(std::fs::read(copy(&tmp)).unwrap() == written);
}

#[test]
fn a_new_database_needs_no_copy() {
    let tmp = TempDir::new().unwrap();
    Db::open(&database(&tmp)).unwrap();
    assert!(!tmp.path().join("backups").exists());
}

#[test]
fn a_change_that_fails_leaves_the_database_as_it_was() {
    let tmp = second_version();
    let c = Connection::open(database(&tmp)).unwrap();
    // In the way of what 003 adds. A full disk ends the change in the same way.
    c.execute_batch("ALTER TABLE conversations ADD COLUMN title TEXT")
        .unwrap();

    let error = Db::open(&database(&tmp)).err().unwrap();

    let error = format!("{error:#}");
    let expected = "cannot change the database for this version, so it is as before: ";
    assert!(error.starts_with(expected), "{error}");
    assert!(error.contains("duplicate column name"), "{error}");
    assert_eq!(number(&database(&tmp), "PRAGMA user_version"), 2);
}

#[test]
fn no_copy_means_no_change() {
    let tmp = first_version();
    // Nothing can be put in there.
    std::fs::write(tmp.path().join("backups"), "").unwrap();

    let started = Command::new("timeout")
        .args(["20", env!("CARGO_BIN_EXE_ai-agent-manager"), "serve"])
        .env("HOME", tmp.path())
        .env("AGENT_MANAGER_DATA_DIR", tmp.path())
        .env("AGENT_MANAGER_AGENTS_DIR", tmp.path().join("agents"))
        .env("XDG_RUNTIME_DIR", tmp.path())
        .env("AGENT_MANAGER_PORT", "0")
        .env("AGENT_MANAGER_TPM", tmp.path().join("no-tpm"))
        .output()
        .unwrap();

    assert_eq!(started.status.code(), Some(1));
    let error = String::from_utf8_lossy(&started.stderr);
    assert!(error.contains("cannot copy the database"), "{error}");
    assert!(error.contains("backups"), "{error}");
    assert_first_version(&database(&tmp));

    // With a place for the copy, it goes on.
    std::fs::remove_file(tmp.path().join("backups")).unwrap();
    Db::open(&database(&tmp)).unwrap();
    assert_first_version(&copy(&tmp));
    assert_eq!(number(&database(&tmp), "PRAGMA user_version"), 7);
}
