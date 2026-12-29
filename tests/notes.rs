use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ai_agent_manager::api::{App, router};
use ai_agent_manager::auth::set_password;
use ai_agent_manager::chat::Chats;
use ai_agent_manager::config::Config;
use ai_agent_manager::db::Db;
use ai_agent_manager::events::{Event, Events};
use ai_agent_manager::notes::{self, Mark};
use ai_agent_manager::section::Section;
use ai_agent_manager::tools::Queues;
use futures_util::future::FutureExt;
use reqwest::header::{COOKIE, SET_COOKIE};
use reqwest::{Client, Method, Response, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::timeout;

const PASSWORD: &str = "correct horse";
/// The path of the notes of General.
const GENERAL: &str = "/api/general/notes";

/// The router on a random port, logged in, with everything in a temporary folder.
struct Server {
    app: App,
    url: String,
    client: Client,
    cookie: String,
    _tmp: TempDir,
}

async fn start() -> Server {
    let tmp = TempDir::new().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let db = Db::open(&tmp.path().join("manager.db")).unwrap();
    set_password(&db, PASSWORD).await.unwrap();
    let app = App {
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
            port,
            allowed_hosts: Vec::new(),
        }),
        db,
        events: Events::default(),
        chats: Chats::default(),
        queues: Queues::default(),
        no_commands: Default::default(),
    };
    let service = router(app.clone());
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let url = format!("http://127.0.0.1:{port}");
    let client = Client::builder().no_proxy().build().unwrap();
    let response = client
        .post(format!("{url}/api/login"))
        .json(&json!({ "password": PASSWORD }))
        .send()
        .await
        .unwrap();
    let cookie = response.headers()[SET_COOKIE].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    Server {
        app,
        url,
        client,
        cookie,
        _tmp: tmp,
    }
}

impl Server {
    async fn request(&self, method: Method, path: &str, body: Option<Value>) -> Response {
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.url))
            .header(COOKIE, &self.cookie);
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await.unwrap()
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let response = self.request(method, path, body).await;
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.send(Method::GET, path, None).await
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.send(Method::POST, path, Some(body)).await
    }

    async fn agent(&self, name: &str) -> String {
        let new = json!({ "name": name, "description": "Helps", "body": "You help.\n" });
        let (status, agent) = self.post("/api/agents", new).await;
        assert_eq!(status, StatusCode::CREATED, "{agent}");
        agent["id"].as_str().unwrap().to_owned()
    }

    async fn add(&self, agent_id: &str, body: &str) -> Value {
        let path = format!("/api/agents/{agent_id}/notes");
        let (status, note) = self.post(&path, json!({ "body": body })).await;
        assert_eq!(status, StatusCode::CREATED, "{note}");
        note
    }

    /// The path of a note, for `delete`, or with an end such as `/mark`.
    fn note(note: &Value, end: &str) -> String {
        format!("/api/notes/{}{end}", note["id"].as_str().unwrap())
    }

    async fn mark(&self, note: &Value, body: Value) -> (StatusCode, Value) {
        self.post(&Server::note(note, "/mark"), body).await
    }

    async fn delete(&self, note: &Value) -> (StatusCode, Value) {
        self.send(Method::DELETE, &Server::note(note, ""), None)
            .await
    }

    async fn bodies(&self, path: &str) -> Vec<String> {
        let (status, notes) = self.get(path).await;
        assert_eq!(status, StatusCode::OK, "{notes}");
        let notes = notes.as_array().unwrap();
        notes
            .iter()
            .map(|note| note["body"].as_str().unwrap().to_owned())
            .collect()
    }
}

fn assert_refused(answer: (StatusCode, Value), status: StatusCode, code: &str) {
    assert_eq!((answer.0, &answer.1["code"]), (status, &json!(code)));
}

#[tokio::test]
async fn the_operator_adds_lists_and_marks_notes() {
    let s = start().await;
    let id = s.agent("helper").await;

    let note = s.add(&id, "Use the blue logo.").await;

    assert_eq!(note["author"], "operator");
    assert_eq!(unmarked(&note), note);
    assert!(note["created_at"].as_str().unwrap().ends_with('Z'));
    let path = format!("/api/agents/{id}/notes");
    assert_eq!(s.get(&path).await.1, json!([note]));

    // A note has one mark, and a new one replaces it.
    for mark in ["outdated", "wrong", "outdated"] {
        let (status, marked) = s.mark(&note, json!({ "mark": mark })).await;
        assert_eq!(status, StatusCode::OK, "{marked}");
        assert_eq!(marked["mark"], mark);
        assert_eq!(marked["marked_by"], "operator");
        assert!(marked["marked_at"].as_str().unwrap().ends_with('Z'));
        // Everything else is as before.
        assert_eq!(unmarked(&marked), note);
        assert_eq!(s.get(&path).await.1, json!([marked]));
    }
}

/// The same note without a mark.
fn unmarked(note: &Value) -> Value {
    let mut note = note.clone();
    for field in ["mark", "marked_by", "marked_at"] {
        note[field] = Value::Null;
    }
    note
}

#[tokio::test]
async fn a_mark_can_be_removed() {
    let s = start().await;
    let id = s.agent("helper").await;
    let note = s.add(&id, "Use the blue logo.").await;
    for mark in ["outdated", "wrong"] {
        s.mark(&note, json!({ "mark": mark })).await;

        let (status, answer) = s.mark(&note, json!({ "mark": null })).await;

        assert_eq!((status, &answer), (StatusCode::OK, &note));
        let path = format!("/api/agents/{id}/notes");
        assert_eq!(s.get(&path).await.1, json!([note]));
    }
}

#[tokio::test]
async fn an_outdated_note_can_say_how_it_is_now() {
    let s = start().await;
    let id = s.agent("helper").await;
    let note = s.add(&id, "The registrar is Alpha.").await;

    let now = json!({ "mark": "outdated", "now": "The registrar is Beta." });
    let (status, marked) = s.mark(&note, now).await;

    assert_eq!(
        (status, &marked["mark"]),
        (StatusCode::OK, &json!("outdated"))
    );
    assert_eq!(marked["id"], note["id"]);
    let notes = s.get(&format!("/api/agents/{id}/notes")).await.1;
    assert_eq!(notes.as_array().unwrap().len(), 2);
    assert_eq!(notes[0]["body"], "The registrar is Beta.");
    assert_eq!(notes[0]["author"], "operator");
    assert_eq!(notes[0]["mark"], Value::Null);
    assert_eq!(notes[1], marked);
}

/// As a browser sends them, or as they are in a text from Windows.
#[tokio::test]
async fn every_line_break_is_the_same() {
    let s = start().await;
    let id = s.agent("helper").await;
    let path = format!("/api/agents/{id}/notes");

    let sent = "\ta\r\nb\rc\n\r\nd\r\n";
    let note = s.add(&id, sent).await;
    assert_eq!(note["body"], "\ta\nb\nc\n\nd\n");
    let now = json!({ "mark": "outdated", "now": "e\r\nf" });
    assert_eq!(s.mark(&note, now).await.0, StatusCode::OK);
    assert_eq!(s.get(&path).await.1[0]["body"], "e\nf");
    // Each counts once.
    let longest = format!("a{}", "\r\n".repeat(3999));
    let longest = s.add(&id, &longest).await;
    assert_eq!(longest["body"].as_str().unwrap().len(), 4000);

    let refused = s.post(&path, json!({ "body": "a\u{7f}" })).await;
    let sentence = "A note cannot have control characters, besides line breaks and tabs.";
    assert!(refused.1.to_string().contains(sentence), "{refused:?}");
}

#[tokio::test]
async fn a_new_text_that_is_refused_leaves_the_note_unmarked() {
    let s = start().await;
    let id = s.agent("helper").await;
    let note = s.add(&id, "The registrar is Alpha.").await;
    let invalid = StatusCode::UNPROCESSABLE_ENTITY;

    for now in [
        json!(""),
        json!(" \n"),
        json!("é".repeat(4001)),
        json!("a\0"),
        json!(5),
    ] {
        let answer = s
            .mark(&note, json!({ "mark": "outdated", "now": now }))
            .await;
        assert_refused(answer, invalid, "invalid_note");
    }
    // How it is now makes only sense for something that has changed.
    for mark in [json!("wrong"), json!(null)] {
        let answer = s.mark(&note, json!({ "mark": mark, "now": "Beta." })).await;
        assert_refused(answer, invalid, "invalid_note");
    }

    let notes = s.get(&format!("/api/agents/{id}/notes")).await.1;
    assert_eq!(notes, json!([note]));
}

#[tokio::test]
async fn a_new_text_that_cannot_be_saved_leaves_the_note_unmarked() {
    let s = start().await;
    let id = s.agent("helper").await;
    let note = s.add(&id, "The registrar is Alpha.").await;
    s.app
        .db
        .call(|c| {
            Ok(c.execute_batch(
                "CREATE TRIGGER full BEFORE INSERT ON notes
                 BEGIN SELECT raise(FAIL, 'the disk is full'); END",
            )?)
        })
        .await
        .unwrap();

    let now = json!({ "mark": "outdated", "now": "The registrar is Beta." });
    let answer = s.mark(&note, now).await;

    assert_refused(answer, StatusCode::INTERNAL_SERVER_ERROR, "internal");
    let notes = s.get(&format!("/api/agents/{id}/notes")).await.1;
    assert_eq!(notes, json!([note]));
}

#[tokio::test]
async fn a_deleted_note_is_gone() {
    let s = start().await;
    let id = s.agent("helper").await;
    let mut notes = Vec::new();
    for body in ["One.", "Two.", "Three."] {
        notes.push(s.add(&id, body).await);
    }
    s.mark(&notes[1], json!({ "mark": "wrong" })).await;

    assert_eq!(
        s.delete(&notes[1]).await,
        (StatusCode::NO_CONTENT, Value::Null)
    );

    let path = format!("/api/agents/{id}/notes");
    assert_eq!(s.bodies(&path).await, ["Three.", "One."]);
    let missing = StatusCode::NOT_FOUND;
    assert_refused(s.delete(&notes[1]).await, missing, "not_found");
    let answer = s.mark(&notes[1], json!({ "mark": null })).await;
    assert_refused(answer, missing, "not_found");
}

/// Whether one of the three files of the database has this text.
fn is_in_the_files(s: &Server, text: &str) -> bool {
    ["manager.db", "manager.db-wal", "manager.db-shm"]
        .iter()
        .any(|name| {
            let content = std::fs::read(s.app.config.data_dir.join(name)).unwrap();
            let mut parts = content.windows(text.len());
            parts.any(|part| part == text.as_bytes())
        })
}

#[tokio::test]
async fn the_text_of_a_deleted_note_is_not_in_the_database_files() {
    let s = start().await;
    let id = s.agent("helper").await;
    // Short ones share a page of the file, and the longest needs several.
    let text = |i: usize| format!("secret-{i:02}-text ").repeat([1, 20, 250][i % 3]);
    let mut notes = Vec::new();
    for i in 0..30 {
        notes.push(s.add(&id, &text(i)).await);
    }
    // This makes them longer, so that they move in the file.
    for note in &notes {
        s.mark(note, json!({ "mark": "outdated" })).await;
    }
    assert!((0..30).all(|i| is_in_the_files(&s, &format!("secret-{i:02}"))));

    for (i, note) in notes.iter().enumerate().filter(|(i, _)| i % 5 != 0) {
        assert_eq!(s.delete(note).await.0, StatusCode::NO_CONTENT);
        assert!(!is_in_the_files(&s, &format!("secret-{i:02}")), "{i}");
    }

    let left = s.bodies(&format!("/api/agents/{id}/notes")).await;
    let expected: Vec<_> = (0..30).rev().filter(|i| i % 5 == 0).map(text).collect();
    assert_eq!(left, expected);
}

#[tokio::test]
async fn notes_come_newest_first_in_pages() {
    let s = start().await;
    let id = s.agent("helper").await;
    let mut ids = Vec::new();
    for i in 0..60 {
        let note = s.add(&id, &format!("note {i}")).await;
        ids.push(note["id"].as_str().unwrap().to_owned());
    }
    // All in the same second, so only a stable order can page through them.
    s.app
        .db
        .call(|c| Ok(c.execute("UPDATE notes SET created_at = '2026-01-01T00:00:00Z'", [])?))
        .await
        .unwrap();
    let path = format!("/api/agents/{id}/notes");

    let first = s.bodies(&path).await;
    assert_eq!(first.len(), 50);
    assert_eq!(
        (first[0].as_str(), first[49].as_str()),
        ("note 59", "note 10")
    );
    let next = s
        .bodies(&format!("{path}?before={}&limit=3", ids[10]))
        .await;
    assert_eq!(next, ["note 9", "note 8", "note 7"]);
    assert_eq!(s.bodies(&format!("{path}?limit=200")).await.len(), 60);
    assert!(
        s.bodies(&format!("{path}?before={}", ids[0]))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn unknown_things_and_invalid_input_are_refused() {
    let s = start().await;
    let id = s.agent("helper").await;
    let other = s.agent("other").await;
    let theirs = s.add(&other, "Theirs.").await;
    let path = format!("/api/agents/{id}/notes");
    let missing = StatusCode::NOT_FOUND;
    let invalid = StatusCode::UNPROCESSABLE_ENTITY;

    let answer = s.get("/api/agents/none/notes").await;
    assert_refused(answer, missing, "not_found");
    let answer = s
        .post("/api/agents/none/notes", json!({ "body": "x" }))
        .await;
    assert_refused(answer, missing, "not_found");
    for before in ["none", theirs["id"].as_str().unwrap()] {
        let answer = s.get(&format!("{path}?before={before}")).await;
        assert_refused(answer, missing, "not_found");
    }
    let none = json!({ "id": "none" });
    let answer = s.mark(&none, json!({ "mark": "wrong" })).await;
    assert_refused(answer, missing, "not_found");
    assert_refused(s.delete(&none).await, missing, "not_found");

    for limit in ["0", "201", "-1", "many"] {
        let answer = s.get(&format!("{path}?limit={limit}")).await;
        assert_refused(answer, invalid, "invalid_note");
    }
    for body in [
        json!({ "body": "" }),
        json!({ "body": "  \n " }),
        json!({ "body": "é".repeat(4001) }),
        json!({ "body": "a\u{1b}[1mb" }),
        json!({ "body": 1 }),
        json!({}),
    ] {
        assert_refused(s.post(&path, body).await, invalid, "invalid_note");
    }
    // The second is what a page from before `outdated` sends. It must not remove
    // a mark.
    s.mark(&theirs, json!({ "mark": "outdated" })).await;
    for mark in [
        json!({ "mark": "old" }),
        json!({ "wrong": true }),
        json!({ "mark": null, "wrong": true }),
        json!({}),
    ] {
        assert_refused(s.mark(&theirs, mark).await, invalid, "invalid_note");
    }
    let notes = s.get(&format!("/api/agents/{other}/notes")).await.1;
    assert_eq!(notes[0]["mark"], "outdated");
    assert!(s.bodies(&path).await.is_empty());
    s.add(&id, &"é".repeat(4000)).await;
}

#[tokio::test]
async fn notes_of_an_archived_agent_are_read_only() {
    let s = start().await;
    let id = s.agent("helper").await;
    let note = s.add(&id, "Kept.").await;
    let archive = format!("/api/agents/{id}/archive");
    assert_eq!(s.send(Method::POST, &archive, None).await.0, StatusCode::OK);
    let path = format!("/api/agents/{id}/notes");

    assert_eq!(s.bodies(&path).await, ["Kept."]);
    let answer = s.post(&path, json!({ "body": "x" })).await;
    assert_refused(answer, StatusCode::CONFLICT, "archived");
    for mark in [
        json!({ "mark": "wrong" }),
        json!({ "mark": "outdated", "now": "x" }),
    ] {
        let answer = s.mark(&note, mark).await;
        assert_refused(answer, StatusCode::CONFLICT, "archived");
    }
    assert_refused(s.delete(&note).await, StatusCode::CONFLICT, "archived");
    assert_eq!(s.get(&path).await.1, json!([note]));
}

#[tokio::test]
async fn the_operator_writes_marks_and_deletes_notes_in_general() {
    let s = start().await;
    let mut events = s.app.events.subscribe();
    let mut announced = || {
        let event = serde_json::to_value(events.try_recv().unwrap()).unwrap();
        assert_eq!(event, json!({ "type": "note.changed", "agent_id": null }));
        assert!(events.try_recv().is_err());
    };

    let (status, note) = s
        .post(GENERAL, json!({ "body": "The logo is blue." }))
        .await;

    assert_eq!(status, StatusCode::CREATED, "{note}");
    let expected = json!({
        "id": note["id"],
        "author": "operator",
        "author_id": null,
        "author_name": null,
        "body": "The logo is blue.",
        "mark": null,
        "marked_by": null,
        "marked_at": null,
        "created_at": note["created_at"],
    });
    assert_eq!(note, expected);
    announced();
    assert_eq!(s.get(GENERAL).await.1, json!([note]));

    let now = json!({ "mark": "outdated", "now": "The logo is red." });
    let (status, marked) = s.mark(&note, now).await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    assert_eq!(
        (&marked["mark"], &marked["marked_by"]),
        (&json!("outdated"), &json!("operator"))
    );
    announced();
    let notes = s.get(GENERAL).await.1;
    assert_eq!(notes[0]["body"], "The logo is red.");
    assert_eq!(notes[1], marked);
    assert_eq!(
        s.mark(&note, json!({ "mark": null })).await,
        (StatusCode::OK, note.clone())
    );
    announced();

    // In pages, like the notes of an agent.
    s.post(GENERAL, json!({ "body": "The font is Inter." }))
        .await;
    announced();
    let newest = s.bodies(&format!("{GENERAL}?limit=2")).await;
    assert_eq!(newest, ["The font is Inter.", "The logo is red."]);
    let before = notes[0]["id"].as_str().unwrap();
    let older = s.bodies(&format!("{GENERAL}?before={before}")).await;
    assert_eq!(older, ["The logo is blue."]);

    assert_eq!(s.delete(&note).await, (StatusCode::NO_CONTENT, Value::Null));
    announced();
    assert_eq!(s.bodies(GENERAL).await, newest);

    let invalid = StatusCode::UNPROCESSABLE_ENTITY;
    let answer = s.post(GENERAL, json!({ "body": " " })).await;
    assert_refused(answer, invalid, "invalid_note");
    let answer = s.get(&format!("{GENERAL}?limit=0")).await;
    assert_refused(answer, invalid, "invalid_note");
}

#[tokio::test]
async fn a_note_of_general_has_the_name_of_its_author_after_archiving() {
    let s = start().await;
    let id = s.agent("helper").await;
    let author = id.clone();
    let add = s.app.db.call(move |c| {
        Ok(c.execute(
            "INSERT INTO notes (id, agent_id, author, author_id, body, created_at)
             VALUES ('n1', NULL, 'agent', ?1, 'Ours.', '2026-12-26T00:00:00Z')",
            [author],
        )?)
    });
    add.await.unwrap();
    let archive = format!("/api/agents/{id}/archive");
    assert_eq!(s.send(Method::POST, &archive, None).await.0, StatusCode::OK);

    let (_, notes) = s.get(GENERAL).await;

    let note = &notes[0];
    let author = [&note["author"], &note["author_id"], &note["author_name"]];
    assert_eq!(author, [&json!("agent"), &json!(id), &json!("helper")]);
    // It is not a note of the archived agent, so it can be changed.
    let (status, marked) = s.mark(note, json!({ "mark": "wrong" })).await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    assert_eq!(marked["author_name"], "helper");
    assert_eq!(s.delete(note).await.0, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn notes_of_general_and_of_an_agent_do_not_mix() {
    let s = start().await;
    let id = s.agent("helper").await;
    let path = format!("/api/agents/{id}/notes");
    let own = s.add(&id, "Mine.").await;
    let (_, general) = s.post(GENERAL, json!({ "body": "Ours." })).await;

    assert_eq!(s.get(&path).await.1, json!([own]));
    assert_eq!(s.get(GENERAL).await.1, json!([general]));
    for (path, foreign) in [(&*path, &general), (GENERAL, &own)] {
        let before = foreign["id"].as_str().unwrap();
        let answer = s.get(&format!("{path}?before={before}")).await;
        assert_refused(answer, StatusCode::NOT_FOUND, "not_found");
    }

    // How it is now goes to where the note is.
    for note in [&own, &general] {
        let now = format!("New: {}", note["body"].as_str().unwrap());
        s.mark(note, json!({ "mark": "outdated", "now": now }))
            .await;
    }
    assert_eq!(s.bodies(&path).await, ["New: Mine.", "Mine."]);
    assert_eq!(s.bodies(GENERAL).await, ["New: Ours.", "Ours."]);
    s.delete(&general).await;
    assert_eq!(s.bodies(&path).await, ["New: Mine.", "Mine."]);
    assert_eq!(s.bodies(GENERAL).await, ["New: Ours."]);
}

#[tokio::test]
async fn every_change_of_a_note_tells_the_browser() {
    let s = start().await;
    let id = s.agent("helper").await;
    let mut events = s.request(Method::GET, "/api/events", None).await;
    let mut next = async || {
        let chunk = tokio::time::timeout(Duration::from_secs(5), events.chunk());
        let chunk = chunk.await.expect("no event").unwrap().unwrap();
        String::from_utf8(chunk.to_vec()).unwrap()
    };
    let changed = format!("data: {{\"type\":\"note.changed\",\"agent_id\":\"{id}\"}}\n\n");

    assert!(next().await.contains("web.version"));
    let note = s.add(&id, "One.").await;
    assert_eq!(next().await, changed);
    s.mark(&note, json!({ "mark": "outdated", "now": "Two." }))
        .await;
    assert_eq!(next().await, changed);
    s.delete(&note).await;
    assert_eq!(next().await, changed);
    // Once for each of them.
    s.add(&s.agent("other").await, "Theirs.").await;
    assert!(next().await.contains("agent.changed"));
}

#[tokio::test]
async fn a_change_is_announced_even_if_nobody_waits_for_it() {
    let server = start().await;
    let agent = server.agent("webmaster").await;
    let section = Section::Agent(agent.clone());
    let mut events = server.app.events.subscribe();
    let mut announced = async || {
        let event = timeout(Duration::from_secs(30), events.recv()).await;
        let event = event.unwrap().unwrap();
        assert!(matches!(event, Event::NoteChanged { agent_id: Some(id) } if id == agent));
        notes::list(&server.app, &section, None, 10).await.unwrap()
    };

    // As when the browser is closed: the request ends while it waits for the
    // database.
    let added = notes::add(&server.app, &section, "It is up.");
    drop(added.now_or_never());
    let note = announced().await.remove(0);

    let marked = notes::mark(&server.app, &note.id, Some(Mark::Wrong), None);
    drop(marked.now_or_never());
    assert_eq!(announced().await[0].mark, Some(Mark::Wrong));

    let deleted = notes::delete(&server.app, &note.id);
    drop(deleted.now_or_never());
    assert_eq!(announced().await.len(), 0);
}
