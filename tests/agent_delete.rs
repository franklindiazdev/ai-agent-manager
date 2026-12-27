//! Deleting an agent: what goes with it, what stays, and when it is refused.

use std::fs::{self, File, Permissions};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use ai_agent_manager::access;
use ai_agent_manager::agents::delete;
use ai_agent_manager::events::Event;
use ai_agent_manager::files::{self, NewFile};
use ai_agent_manager::section::{Section, Writer};
use reqwest::{Method, StatusCode};
use rusqlite::types::ValueRef;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::{Instant, sleep};

use common::{HANG, OK, PATIENCE, Server, start, text};

mod common;

/// In everything that only the deleted agent has.
const SECRET: &str = "only-of-this-one";

fn folder(server: &Server, id: &str) -> PathBuf {
    server.app.config.data_dir.join("agents").join(id)
}

fn role_file(server: &Server) -> PathBuf {
    server.app.config.agents_dir.join("webmaster.md")
}

async fn archive(server: &Server) {
    let path = format!("/api/agents/{}/archive", server.agent_id);
    assert_eq!(server.post(&path).await.0, StatusCode::OK);
}

async fn delete(server: &Server, query: &str) -> (StatusCode, Value) {
    let path = format!("/api/agents/{}{query}", server.agent_id);
    server.send(Method::DELETE, &path, None).await
}

async fn assert_deleted(server: &Server, query: &str) {
    assert_eq!(
        delete(server, query).await,
        (StatusCode::NO_CONTENT, Value::Null)
    );
}

/// Runs SQL with `?1` as the id of the agent of the server.
async fn run(server: &Server, sql: &'static str) {
    let id = server.agent_id.clone();
    let done = server.app.db.call(move |c| Ok(c.execute(sql, [id])?));
    done.await.unwrap();
}

async fn save(server: &Server, section: &Section, writer: &Writer, name: &str) -> String {
    let new = NewFile {
        name: name.to_owned(),
        content: format!("{name}: {SECRET}").into_bytes(),
        secret: false,
        replace: true,
        seen: None,
        over_other_kinds: true,
    };
    let saved = files::save(&server.app, section, writer, new).await;
    saved.unwrap().id
}

/// Every row of every table about agents, as text.
async fn rows(server: &Server) -> Vec<String> {
    let rows = server.app.db.call(|c| {
        let mut tables: Vec<String> = c
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        tables.retain(|table| !["settings", "logins"].contains(&&**table));
        assert!(tables.len() >= 12, "{tables:?}");
        let mut found = Vec::new();
        for table in tables {
            let mut statement = c.prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))?;
            let columns = statement.column_count();
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let values = (0..columns).map(|i| match row.get_ref_unwrap(i) {
                    ValueRef::Text(text) => String::from_utf8_lossy(text).into_owned(),
                    other => format!("{other:?}"),
                });
                found.push(format!(
                    "{table}: {}",
                    values.collect::<Vec<_>>().join(" | ")
                ));
            }
        }
        Ok(found)
    });
    rows.await.unwrap()
}

/// Gives the agent of the server something of each kind.
async fn fill(server: &Server) {
    let id = &server.agent_id;
    let (own, itself) = (Section::Agent(id.clone()), Writer::Agent(id.clone()));
    server.script(OK);
    let conversation = server.conversation().await;
    server.ask(&conversation, SECRET).await;
    for sql in [
        "INSERT INTO steps (id, message_id, kind, place, input, state, created_at)
             SELECT 's', messages.id, 'command', 0, 'only-of-this-one', 'done', ''
             FROM messages JOIN conversations ON conversations.id = conversation_id
             WHERE agent_id = ?1 LIMIT 1",
        "INSERT INTO tool_receipts VALUES (?1, 'r', 'd', 'only-of-this-one')",
        "INSERT INTO ssh_keys VALUES (?1, 'only-of-this-one', x'01', x'02', '')",
        "INSERT INTO ssh_servers VALUES ('v', ?1, 'me', 'only-of-this-one', 22, '[]', '')",
        "INSERT INTO notes (id, agent_id, author, author_id, body, created_at)
             VALUES ('n1', ?1, 'agent', ?1, 'only-of-this-one', '')",
        "INSERT INTO notes (id, agent_id, author, body, created_at)
             VALUES ('n2', ?1, 'operator', 'only-of-this-one', '')",
    ] {
        run(server, sql).await;
    }
    let mut allowed = access::get(&server.app, id).await.unwrap();
    allowed.commands = true;
    allowed.general = true;
    access::set(&server.app, id, allowed, false).await.unwrap();
    save(server, &own, &itself, "own.txt").await;
    let scan = save(server, &own, &Writer::Operator, "scan.pdf").await;
    // Somebody has read it.
    let converted = "UPDATE files SET converted = 'text' WHERE id = ?1 RETURNING content_id";
    let content = server
        .app
        .db
        .call(move |c| Ok(c.query_row(converted, [scan], |row| row.get::<_, String>(0))?));
    let contents = server.app.config.data_dir.join("files");
    let converted = contents.join(format!("{}.txt", content.await.unwrap()));
    fs::write(converted, SECRET).unwrap();
    let installed = folder(server, id).join("home/.local/bin");
    fs::create_dir_all(&installed).unwrap();
    fs::write(installed.join("tool"), SECRET).unwrap();
}

#[tokio::test]
async fn all_that_the_app_keeps_about_an_agent_goes() {
    let mut server = start().await;
    // Another agent, which keeps the same things.
    let doomed = server.create_agent("helper").await;
    fill(&server).await;
    let other = std::mem::replace(&mut server.agent_id, doomed);
    let mut before = rows(&server).await;
    before.retain(|row| !row.contains("helper"));
    // The rows of `fill` have fixed ids.
    for sql in [
        "UPDATE steps SET id = 's of ' || ?1",
        "UPDATE ssh_servers SET id = 'v of ' || ?1",
        "UPDATE notes SET id = id || ' of ' || ?1",
    ] {
        run(&server, sql).await;
    }
    fill(&server).await;
    let work = access::get(&server.app, &server.agent_id)
        .await
        .unwrap()
        .work_dir;
    fs::create_dir_all(&work).unwrap();
    archive(&server).await;

    assert_deleted(&server, "").await;

    // As it was before, but for the new ids.
    let suffix = format!(" of {}", server.agent_id);
    let left: Vec<String> = rows(&server).await;
    let left: Vec<String> = left.iter().map(|row| row.replace(&suffix, "")).collect();
    assert_eq!(left, before);
    assert!(!folder(&server, &server.agent_id).exists());
    assert!(
        folder(&server, &other)
            .join("home/.local/bin/tool")
            .exists()
    );
    let contents = fs::read_dir(server.app.config.data_dir.join("files")).unwrap();
    // Two files and a converted text of the other one.
    assert_eq!(contents.count(), 3);
    // Its folders are the operator's.
    assert!(work.exists());
    let (status, agents) = server.get("/api/agents").await;
    assert_eq!(
        (status, agents.as_array().unwrap().len()),
        (StatusCode::OK, 1)
    );
}

fn is_in_the_database_files(server: &Server) -> bool {
    ["manager.db", "manager.db-wal"].iter().any(|name| {
        let content = fs::read(server.app.config.data_dir.join(name)).unwrap();
        let mut parts = content.windows(SECRET.len());
        parts.any(|part| part == SECRET.as_bytes())
    })
}

#[tokio::test]
async fn what_is_deleted_is_not_in_the_files_of_the_database() {
    let server = start().await;
    fill(&server).await;
    assert!(is_in_the_database_files(&server));
    archive(&server).await;

    assert_deleted(&server, "").await;

    assert!(!is_in_the_database_files(&server));
}

/// The app was stopped right after the change of the database.
#[tokio::test]
async fn what_was_deleted_before_a_stop_is_not_in_the_files_after_the_next_start() {
    let server = start().await;
    for sql in [
        "INSERT INTO notes (id, author, body, created_at)
             VALUES ('n', 'operator', 'only-of-this-one', '')",
        "DELETE FROM notes",
        "INSERT INTO removed_agents VALUES ('gone')",
    ] {
        server.execute(sql).await;
    }
    assert!(is_in_the_database_files(&server));

    delete::finish(&server.app).await.unwrap();

    assert!(!is_in_the_database_files(&server));
}

#[tokio::test]
async fn what_it_added_to_general_stays_with_its_name() {
    let mut server = start().await;
    fill(&server).await;
    let itself = Writer::Agent(server.agent_id.clone());
    save(&server, &Section::General, &itself, "Plan.md").await;
    save(&server, &Section::General, &Writer::Operator, "House.md").await;
    run(
        &server,
        "INSERT INTO notes (id, author, author_id, body, created_at)
             VALUES ('g', 'agent', ?1, 'For all.', '')",
    )
    .await;
    archive(&server).await;

    assert_deleted(&server, "?file=true").await;
    // It has the name again, but nothing of the old one.
    server.agent_id = server.create_agent("webmaster").await;

    let authors = async |path: &str| {
        let (status, list) = server.get(path).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let list = list.as_array().unwrap().iter();
        list.map(|it| json!([it["author"], it["author_id"], it["author_name"]]))
            .collect::<Vec<_>>()
    };
    let gone = json!(["agent", null, "webmaster (deleted)"]);
    let operator = json!(["operator", null, null]);
    assert_eq!(
        authors("/api/general/notes").await,
        std::slice::from_ref(&gone)
    );
    assert_eq!(authors("/api/general/files").await, [operator, gone]);
    for part in ["notes", "files", "conversations"] {
        let own = authors(&format!("/api/agents/{}/{part}", server.agent_id)).await;
        assert!(own.is_empty(), "{part}: {own:?}");
    }

    // The operator can still do everything with it.
    let mark = Some(json!({ "mark": "outdated" }));
    let (status, note) = server.send(Method::POST, "/api/notes/g/mark", mark).await;
    assert_eq!(
        (status, &note["author_name"]),
        (StatusCode::OK, &json!("webmaster (deleted)"))
    );
    save(&server, &Section::General, &Writer::Operator, "Plan.md").await;
    let operator = json!(["operator", null, null]);
    assert_eq!(
        authors("/api/general/files").await,
        [operator.clone(), operator]
    );
    let (status, _) = server.send(Method::DELETE, "/api/notes/g", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn only_an_archived_agent_can_be_deleted() {
    let server = start().await;
    fill(&server).await;
    let before = rows(&server).await;

    let (status, refusal) = delete(&server, "?file=true").await;

    assert_eq!(
        (status, &refusal["code"]),
        (StatusCode::CONFLICT, &json!("not_archived"))
    );
    assert_eq!(refusal["message"], "Archive this agent before deleting it.");
    assert_eq!(rows(&server).await, before);
    assert!(role_file(&server).exists());

    let unknown = server.send(Method::DELETE, "/api/agents/none", None).await;
    assert_eq!(
        (unknown.0, &unknown.1["code"]),
        (StatusCode::NOT_FOUND, &json!("not_found"))
    );
    let (status, refusal) = delete(&server, "?file=perhaps").await;
    assert_eq!(
        (status, &refusal["code"]),
        (StatusCode::BAD_REQUEST, &json!("bad_request"))
    );
}

#[tokio::test]
async fn an_agent_that_still_does_something_is_not_deleted() {
    let server = start().await;
    fill(&server).await;
    archive(&server).await;
    let before = rows(&server).await;
    // As a command has it.
    let in_use = File::open(folder(&server, &server.agent_id)).unwrap();
    in_use.lock_shared().unwrap();

    let (status, refusal) = delete(&server, "?file=true").await;

    assert_eq!(
        (status, &refusal["code"]),
        (StatusCode::CONFLICT, &json!("busy"))
    );
    let message = "This agent is still stopping. Try again in a moment.";
    assert_eq!(refusal["message"], message);
    assert_eq!(rows(&server).await, before);
    assert!(
        folder(&server, &server.agent_id)
            .join("home/.local/bin/tool")
            .exists()
    );
    assert!(role_file(&server).exists());

    drop(in_use);
    assert_deleted(&server, "").await;
}

#[tokio::test]
async fn an_agent_can_be_deleted_as_soon_as_its_reply_has_stopped() {
    let server = start().await;
    server.script(HANG);
    let conversation = server.conversation().await;
    server.say(&conversation, "Hello").await;
    server.begun(&conversation, "Let me look.").await;
    archive(&server).await;

    let start = Instant::now();
    loop {
        let (status, refusal) = delete(&server, "").await;
        if status == StatusCode::NO_CONTENT {
            break;
        }
        assert_eq!(refusal["code"], "busy");
        assert!(start.elapsed() < PATIENCE, "it never stopped");
        sleep(Duration::from_millis(5)).await;
    }

    assert_eq!(rows(&server).await, Vec::<String>::new());
    assert!(!folder(&server, &server.agent_id).exists());
}

#[tokio::test]
async fn its_file_stays_unless_the_operator_wants_it_deleted() {
    let mut server = start().await;
    let file = role_file(&server);
    let content = fs::read(&file).unwrap();
    archive(&server).await;

    assert_deleted(&server, "?file=false").await;

    assert_eq!(fs::read(&file).unwrap(), content);
    let (_, found) = server.get("/api/agents/importable").await;
    assert_eq!(found[0]["name"], "webmaster");
    let name = json!({ "name": "webmaster" });
    let (status, agent) = server
        .send(Method::POST, "/api/agents/import", Some(name))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{agent}");

    // Now with it. A link goes, and not what it leads to.
    server.agent_id = text(&agent["id"]);
    let target = file.with_file_name("elsewhere");
    fs::rename(&file, &target).unwrap();
    symlink(&target, &file).unwrap();
    archive(&server).await;
    assert_deleted(&server, "?file=true").await;
    assert!(file.symlink_metadata().is_err());
    assert_eq!(fs::read(&target).unwrap(), content);
}

#[tokio::test]
async fn an_agent_without_a_file_that_can_be_read_can_be_deleted() {
    let server = start().await;
    run(
        &server,
        "UPDATE agents SET role_text = 'nothing' WHERE id = ?1",
    )
    .await;
    fs::write(role_file(&server), "nothing").unwrap();
    archive(&server).await;
    fs::remove_file(role_file(&server)).unwrap();

    assert_deleted(&server, "?file=true").await;

    assert_eq!(rows(&server).await, Vec::<String>::new());
}

#[tokio::test]
async fn nothing_is_deleted_if_the_file_cannot_be() {
    let server = start().await;
    fill(&server).await;
    fs::remove_file(role_file(&server)).unwrap();
    fs::create_dir(role_file(&server)).unwrap();
    archive(&server).await;
    let before = rows(&server).await;

    let (status, refusal) = delete(&server, "?file=true").await;

    assert_eq!(
        (status, &refusal["code"]),
        (StatusCode::INTERNAL_SERVER_ERROR, &json!("io"))
    );
    assert!(
        text(&refusal["message"]).contains("webmaster.md"),
        "{refusal}"
    );
    assert_eq!(rows(&server).await, before);
    assert!(
        folder(&server, &server.agent_id)
            .join("home/.local/bin/tool")
            .exists()
    );
    assert_deleted(&server, "").await;
}

#[tokio::test]
async fn the_browser_learns_of_it() {
    let server = start().await;
    archive(&server).await;
    let mut events = server.app.events.subscribe();

    assert_deleted(&server, "").await;

    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        told.push(match event {
            Event::AgentChanged { agent_id } => ("agent", Some(agent_id)),
            Event::NoteChanged { agent_id } => ("note", agent_id),
            Event::FileChanged { agent_id } => ("file", agent_id),
            _ => continue,
        });
    }
    // General shows its name in another way now.
    let id = Some(server.agent_id.clone());
    assert_eq!(told, [("agent", id), ("note", None), ("file", None)]);
}

/// As after a power cut between the database and the folder.
#[tokio::test]
async fn a_folder_that_was_left_goes_at_the_next_start() {
    let server = start().await;
    let kept = folder(&server, &server.agent_id);
    let left = folder(&server, "gone");
    fs::create_dir_all(left.join("home")).unwrap();
    server
        .execute("INSERT INTO removed_agents VALUES ('gone'), ('never')")
        .await;

    delete::finish(&server.app).await.unwrap();

    assert!(!left.exists());
    assert!(kept.exists());
    assert_eq!(
        server.number("SELECT count(*) FROM removed_agents").await,
        0
    );
}

#[tokio::test]
async fn the_program_removes_what_was_left_when_it_starts() {
    let server = start().await;
    server
        .execute("INSERT INTO removed_agents VALUES ('gone')")
        .await;
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    let left = data.join("agents/gone");
    fs::create_dir_all(left.join("home")).unwrap();
    let copy = data.join("manager.db").to_str().unwrap().to_owned();
    let copied = server
        .app
        .db
        .call(move |c| Ok(c.execute("VACUUM INTO ?1", [copy])?));
    copied.await.unwrap();

    let mut program = Command::new(env!("CARGO_BIN_EXE_ai-agent-manager"))
        .arg("serve")
        .env_clear()
        .env("HOME", tmp.path())
        .env("XDG_RUNTIME_DIR", tmp.path())
        .env("AGENT_MANAGER_DATA_DIR", &data)
        .env("AGENT_MANAGER_AGENTS_DIR", tmp.path().join("agents"))
        .env("AGENT_MANAGER_PORT", "0")
        .env("AGENT_MANAGER_TPM", tmp.path().join("no-tpm"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(program.stdout.take().unwrap());
    output.read_line(&mut String::new()).unwrap();
    let start = Instant::now();
    while left.exists() && start.elapsed() < PATIENCE {
        sleep(Duration::from_millis(10)).await;
    }
    program.kill().unwrap();
    program.wait().unwrap();

    assert!(!left.exists());
}

/// Together, they would take what is in a folder away from each other, and all give up.
#[tokio::test]
async fn only_one_at_a_time_removes_folders() {
    let server = start().await;
    let left = folder(&server, "gone");
    fs::create_dir_all(&left).unwrap();
    server
        .execute("INSERT INTO removed_agents VALUES ('gone')")
        .await;
    // Each one tries for a second.
    let agents = left.parent().unwrap();
    fs::set_permissions(agents, Permissions::from_mode(0o500)).unwrap();

    let start = Instant::now();
    let both = tokio::join!(delete::finish(&server.app), delete::finish(&server.app));
    let took = start.elapsed();

    fs::set_permissions(agents, Permissions::from_mode(0o700)).unwrap();
    both.0.unwrap();
    both.1.unwrap();
    assert!(took > Duration::from_millis(1900), "{took:?}");
    // It is still noted.
    delete::finish(&server.app).await.unwrap();
    assert!(!left.exists());
}
