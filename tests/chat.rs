use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use ai_agent_manager::api::App;
use ai_agent_manager::auth::set_password;
use ai_agent_manager::chat::{self, Chats};
use ai_agent_manager::db::Db;
use ai_agent_manager::events::{Event, Events};
use ai_agent_manager::notes;
use ai_agent_manager::section::Section;
use ai_agent_manager::tools::Queues;
use futures_util::future::{FutureExt, join_all};
use reqwest::header::{CONTENT_TYPE, COOKIE};
use reqwest::{Method, Response, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::broadcast::Receiver;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep, timeout};

use common::{
    FOREVER, HANG, OK, PASSWORD, PATIENCE, SAVE_EVERY, Server, TOKEN, part, start, start_with, text,
};

mod common;

const LOST_CONTEXT: &str =
    "Earlier context for this conversation was lost. The agent still has its notes.";
/// For a script: every session to resume is missing.
const NO_SESSION: &str = r#"if [[ " $* " == *" --resume "* ]]; then
    cat /work/fixtures/no-session.jsonl
    exit 1
fi"#;
/// For a script: keeps the messages where Claude Code 2.1.332 and 2.1.358 do.
const KEEP: &str = r#"session=/config/projects/-work/${*: -1}
mkdir -p "$session/subagents/model-calls"
tee -a "$session/subagents/model-calls/calls.jsonl.record" >>"$session.jsonl""#;

impl Server {
    /// Where Claude Code keeps the sessions of the agent.
    fn sessions(&self) -> PathBuf {
        self.work(&self.agent_id, "../claude/projects/-work")
    }

    /// The two places where `KEEP` writes, without the folder before them.
    fn files_of(&self, session: &str) -> Vec<String> {
        let names = [format!("{session}.jsonl"), session.to_owned()];
        let exists = |name: &String| self.sessions().join(name).symlink_metadata().is_ok();
        names.into_iter().filter(exists).collect()
    }

    /// How Claude Code was last told which session to use.
    fn session(&self) -> (String, String) {
        let arguments = fs::read_to_string(self.work(&self.agent_id, "arguments")).unwrap();
        let mut last = arguments.lines().rev();
        let id = last.next().unwrap().to_owned();
        (last.next().unwrap().to_owned(), id)
    }

    async fn title(&self, conversation: &str, title: Value) -> (StatusCode, Value) {
        let path = format!("/api/conversations/{conversation}/title");
        let body = json!({ "title": title });
        self.send(Method::PUT, &path, Some(body)).await
    }

    async fn delete(&self, conversation: &str) -> (StatusCode, Value) {
        let path = format!("/api/conversations/{conversation}");
        self.send(Method::DELETE, &path, None).await
    }

    /// The conversations of the agent, as the page lists them.
    async fn list(&self) -> Vec<Value> {
        let (status, list) = self.get(&Server::conversations(&self.agent_id)).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        list.as_array().unwrap().clone()
    }

    /// The files in the data folder that have this text, in their content or name.
    fn files_with(&self, text: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut folders = vec![self.app.config.data_dir.clone()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let entry = entry.unwrap();
                let named = entry.file_name().to_string_lossy().contains(text);
                let kind = entry.file_type().unwrap();
                if kind.is_dir() {
                    folders.push(entry.path());
                }
                let content = if kind.is_file() {
                    fs::read(entry.path()).unwrap()
                } else {
                    Vec::new()
                };
                let mut parts = content.windows(text.len());
                if named || parts.any(|part| part == text.as_bytes()) {
                    found.push(entry.path());
                }
            }
        }
        found
    }

    async fn events(&self) -> Stream {
        let response = self.request(Method::GET, "/api/events", None).await;
        assert_eq!(response.status(), StatusCode::OK);
        Stream {
            response,
            received: Vec::new(),
        }
    }

    async fn stored_messages(&self) -> i64 {
        self.number("SELECT count(*) FROM messages").await
    }

    /// The messages as another start of the program finds them.
    async fn messages_after_restart(&self, conversation: &str) -> Vec<Value> {
        let app = App {
            config: self.app.config.clone(),
            db: Db::open(&self.app.config.data_dir.join("manager.db")).unwrap(),
            events: Events::default(),
            chats: Chats::default(),
            queues: Queues::default(),
            no_commands: Default::default(),
        };
        let messages = chat::messages(&app, conversation).await.unwrap();
        let messages = serde_json::to_value(messages).unwrap();
        messages.as_array().unwrap().clone()
    }
}

/// The live events, as a browser gets them.
struct Stream {
    response: Response,
    received: Vec<u8>,
}

impl Stream {
    async fn next(&mut self) -> Value {
        // For the whole wait, because signs of life come in between.
        let next = timeout(PATIENCE, self.receive());
        next.await.expect("no event came")
    }

    async fn receive(&mut self) -> Value {
        loop {
            let end = self.received.windows(2).position(|pair| pair == b"\n\n");
            let Some(end) = end else {
                let chunk = self.response.chunk().await.unwrap();
                self.received
                    .extend_from_slice(&chunk.expect("the stream ended"));
                continue;
            };
            let event: Vec<u8> = self.received.drain(..end + 2).collect();
            let event = String::from_utf8(event).unwrap();
            if let Some(data) = event.strip_prefix("data: ") {
                return serde_json::from_str(data).unwrap();
            }
        }
    }

    /// The next event of this type.
    async fn next_of(&mut self, kind: &str) -> Value {
        loop {
            let event = self.next().await;
            if event["type"] == kind {
                return event;
            }
        }
    }
}

/// A reply as a page puts it together: the text that it fetched, and the parts
/// that arrive live. Counts like JavaScript.
struct Page(Vec<u16>);

impl Page {
    fn new(fetched: &Value) -> Page {
        Page(fetched.as_str().unwrap().encode_utf16().collect())
    }

    fn add(&mut self, delta: &Value) {
        let offset = delta["offset"].as_u64().unwrap() as usize;
        let part: Vec<u16> = delta["text"].as_str().unwrap().encode_utf16().collect();
        let have = self.0.len();
        assert!(offset <= have, "something is missing before {delta}");
        // The page has all of a part or nothing of it.
        assert!(offset == have || offset + part.len() <= have, "{delta}");
        if offset == have {
            self.0.extend(part);
        }
    }

    fn text(&self) -> String {
        String::from_utf16(&self.0).unwrap()
    }
}

/// Author, body and state of each message.
fn summary(messages: &[Value]) -> Vec<(&str, &str, &str)> {
    let field = |message: &'_ Value, name: &str| message[name].as_str().map(str::to_owned);
    messages
        .iter()
        .map(|message| {
            for name in ["id", "created_at"] {
                assert!(field(message, name).is_some_and(|value| !value.is_empty()));
            }
            (
                message["author"].as_str().unwrap(),
                message["body"].as_str().unwrap(),
                message["state"].as_str().unwrap(),
            )
        })
        .collect()
}

fn assert_refused(answer: &(StatusCode, Value), status: StatusCode, code: &str) {
    assert_eq!(answer.0, status, "{}", answer.1);
    assert_eq!(answer.1["code"], code, "{}", answer.1);
    let message = answer.1["message"].as_str().unwrap();
    assert!(message.ends_with('.'), "{message}");
}

#[tokio::test]
async fn message_and_reply_are_stored() {
    let server = start().await;
    let conversation = server.conversation().await;

    let reply = server.say(&conversation, "How is the site? ok").await;
    let messages = server.ended(&conversation).await;

    assert_eq!(
        summary(&messages),
        [
            ("operator", "How is the site? ok", "done"),
            ("agent", "The site is up.", "done"),
        ]
    );
    assert_eq!(messages[1]["id"], reply.as_str());
    assert_eq!(messages[1]["error"], Value::Null);
    let created = text(&messages[1]["created_at"]);
    assert_eq!(created.len(), "2026-01-01T00:00:00Z".len(), "{created}");
    assert!(created.ends_with('Z'), "{created}");
    let measured = "SELECT count(*) FROM messages WHERE cost_usd > 0 AND duration_ms > 0";
    assert_eq!(server.number(measured).await, 1);
    assert_eq!(server.messages_after_restart(&conversation).await, messages);
}

#[tokio::test]
async fn second_message_during_a_reply_is_busy() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.say(&conversation, "hang").await;

    let answer = server.try_say(&conversation, "And now?").await;

    assert_refused(&answer, StatusCode::CONFLICT, "busy");
    assert_eq!(server.stored_messages().await, 2);
    server.stop(&conversation).await;
    server.ended(&conversation).await;
}

#[tokio::test]
async fn second_turn_resumes_the_same_session() {
    let server = start().await;
    let conversation = server.conversation().await;

    server.ask(&conversation, "ok").await;
    let (how, first) = server.session();
    assert_eq!(how, "--session-id");

    server.ask(&conversation, "ok again").await;
    assert_eq!(server.session(), ("--resume".to_owned(), first.clone()));

    let other = server.conversation().await;
    server.ask(&other, "ok").await;
    let (how, id) = server.session();
    assert_eq!(how, "--session-id");
    assert_ne!(id, first);
}

#[tokio::test]
async fn lost_session_continues_with_a_notice() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.ask(&conversation, "ok").await;
    let (_, lost) = server.session();
    server.script(&format!("{NO_SESSION}\n{OK}"));

    server.say(&conversation, "Go on").await;
    let messages = server.ended(&conversation).await;

    assert_eq!(
        summary(&messages),
        [
            ("operator", "ok", "done"),
            ("agent", "The site is up.", "done"),
            ("operator", "Go on", "done"),
            ("system", LOST_CONTEXT, "done"),
            ("agent", "The site is up.", "done"),
        ]
    );
    let (how, new) = server.session();
    assert_eq!(how, "--session-id");
    assert_ne!(new, lost);

    // The new session is the one to go on with.
    server.no_script();
    server.ask(&conversation, "ok").await;
    assert_eq!(server.session(), ("--resume".to_owned(), new));
    assert_eq!(server.messages(&conversation).await.len(), 7);
}

#[tokio::test]
async fn failed_first_turn_shows_no_lost_context_notice() {
    let server = start().await;
    let conversation = server.conversation().await;
    let failed = server.ask(&conversation, "api-error").await;
    assert_eq!(failed["state"], "failed");
    server.script(&format!("{NO_SESSION}\n{OK}"));

    server.say(&conversation, "Again").await;
    let messages = server.ended(&conversation).await;

    let expected = [
        ("operator", "api-error", "done"),
        ("agent", "", "failed"),
        ("operator", "Again", "done"),
        ("agent", "The site is up.", "done"),
    ];
    assert_eq!(summary(&messages), expected);
}

#[tokio::test]
async fn reply_finishes_when_no_browser_is_listening() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.script(&format!("sleep 0.5; {OK}"));
    server.say(&conversation, "How is the site?").await;

    // Nobody asks for the messages, and nobody listens to the events.
    let start = Instant::now();
    let done = "SELECT count(*) FROM messages WHERE author = 'agent' AND state = 'done'";
    while server.number(done).await == 0 {
        assert!(start.elapsed() < PATIENCE);
        sleep(Duration::from_millis(20)).await;
    }

    let messages = chat::messages(&server.app, &conversation).await.unwrap();
    assert_eq!(messages[1].body, "The site is up.");
}

#[tokio::test]
async fn reload_during_a_reply_returns_partial_text() {
    let server = start().await;
    let conversation = server.conversation().await;
    let go = server.work(&server.agent_id, "go");
    let wait = "until [[ -f /work/go ]]; do sleep 0.02; done";
    server.script(&format!("{}\n{wait}\n{OK}", part("Let me look.")));
    server.say(&conversation, "How is the site?").await;

    let messages = server.begun(&conversation, "Let me look.").await;
    let expected = [
        ("operator", "How is the site?", "done"),
        ("agent", "Let me look.", "streaming"),
    ];
    assert_eq!(summary(&messages), expected);

    fs::write(go, "").unwrap();
    let messages = server.ended(&conversation).await;
    assert_eq!(
        summary(&messages)[1],
        ("agent", "The site is up.", "done"),
        "the complete reply replaces the preview"
    );
}

#[tokio::test]
async fn stop_keeps_the_text_so_far() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.say(&conversation, "hang").await;
    server.begun(&conversation, "Let me look.").await;

    server.stop(&conversation).await;
    let reply = server.ended(&conversation).await.pop().unwrap();

    assert_eq!(reply["state"], "stopped");
    assert_eq!(reply["body"], "Let me look.");
    assert_eq!(reply["error"], Value::Null);
    // Nothing is running any more, and nothing more is needed.
    server.stop(&conversation).await;
    assert_eq!(server.ask(&conversation, "ok").await["state"], "done");
    let unknown = server.post("/api/conversations/nothing/stop").await;
    assert_refused(&unknown, StatusCode::NOT_FOUND, "not_found");
}

#[tokio::test]
async fn claude_error_marks_the_reply_failed() {
    let server = start().await;
    let conversation = server.conversation().await;

    let reply = server.ask(&conversation, "api-error").await;

    assert_eq!(reply["state"], "failed");
    assert_eq!(reply["error"], "Invalid API key · Fix external API key");
    let reply = server.ask(&conversation, "ok").await;
    assert_eq!(reply["state"], "done");
    assert_eq!(reply["error"], Value::Null);
}

#[tokio::test]
async fn a_wrong_model_is_named_and_can_be_corrected() {
    let server = start().await;
    let conversation = server.conversation().await;
    let edit = async |model: &str| {
        let (_, agents) = server.get("/api/agents").await;
        let mut edit = agents[0].clone();
        edit["model"] = json!(model);
        edit["seen_hash"] = edit["role_hash"].take();
        let path = format!("/api/agents/{}", server.agent_id);
        let (status, answer) = server.send(Method::PUT, &path, Some(edit)).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    };
    edit("claude-nope-9").await;

    for _ in 0..2 {
        let reply = server.ask(&conversation, "wrong-model").await;
        assert_eq!(reply["state"], "failed");
        assert_eq!(
            reply["error"],
            "Claude refused the model \"claude-nope-9\". It does not exist, or your account has \
             no access to it. Change the model in Settings."
        );
    }

    let (_, session) = server.session();
    edit("haiku").await;
    assert_eq!(server.ask(&conversation, "ok").await["state"], "done");
    assert_eq!(server.session(), ("--resume".to_owned(), session));
}

/// The program itself, with its data in this folder.
fn serve(dir: &Path, port: u16) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ai-agent-manager"));
    command
        .arg("serve")
        .env("HOME", dir)
        .env("XDG_RUNTIME_DIR", dir.join("runtime"))
        .env("AGENT_MANAGER_DATA_DIR", dir.join("data"))
        .env("AGENT_MANAGER_AGENTS_DIR", dir.join("agents"))
        .env("AGENT_MANAGER_CLAUDE_BIN", dir.join("claude"))
        .env("AGENT_MANAGER_PORT", port.to_string())
        .env("AGENT_MANAGER_TPM", dir.join("no-tpm"))
        .env_remove("AGENT_MANAGER_ALLOWED_HOSTS")
        .stdin(Stdio::null());
    command
}

#[tokio::test]
async fn restart_marks_unfinished_replies() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    fs::create_dir(&data).unwrap();
    let db = Db::open(&data.join("manager.db")).unwrap();
    set_password(&db, PASSWORD).await.unwrap();
    let rows = "
        INSERT INTO agents VALUES ('a', 'webmaster', '', '', 'active', '2026-01-01T00:00:00Z');
        INSERT INTO conversations (id, agent_id, created_at) VALUES ('c', 'a', '2026-01-01T00:00:00Z');
        INSERT INTO messages (id, conversation_id, author, body, state, created_at) VALUES
            ('1', 'c', 'operator', 'Hello', 'done', '2026-01-01T00:00:00Z'),
            ('2', 'c', 'agent', 'Let me', 'streaming', '2026-01-01T00:00:00Z');";
    db.call(move |c| Ok(c.execute_batch(rows)?)).await.unwrap();
    let states = || async {
        db.call(|c| {
            let mut rows = c.prepare("SELECT body, state, error FROM messages ORDER BY id")?;
            let rows = rows.query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get::<_, Option<String>>(2)?))
            })?;
            Ok(rows.collect::<Result<Vec<(String, String, _)>, _>>()?)
        })
        .await
        .unwrap()
    };
    let hello = ("Hello".to_owned(), "done".to_owned(), None);

    // Another copy, which still writes that reply, has the port.
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let output = serve(tmp.path(), port).output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot listen"), "{stderr}");
    let unfinished = ("Let me".to_owned(), "streaming".to_owned(), None);
    assert_eq!(states().await, [hello.clone(), unfinished]);

    let mut child = serve(tmp.path(), 0).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    let read = BufReader::new(child.stdout.take().unwrap()).read_line(&mut line);
    child.kill().unwrap();
    child.wait().unwrap();
    read.unwrap();
    assert!(line.starts_with("Listening on "), "{line}");
    let error = "The app was restarted during this reply.".to_owned();
    let marked = ("Let me".to_owned(), "failed".to_owned(), Some(error));
    assert_eq!(states().await, [hello, marked]);
}

#[tokio::test]
async fn archived_agent_cannot_chat() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.ask(&conversation, "ok").await;
    let before = server.messages(&conversation).await;
    let archive = format!("/api/agents/{}/archive", server.agent_id);
    assert_eq!(server.post(&archive).await.0, StatusCode::OK);

    let answer = server.try_say(&conversation, "ok").await;
    assert_refused(&answer, StatusCode::CONFLICT, "archived");
    let list = Server::conversations(&server.agent_id);
    let answer = server.post(&list).await;
    assert_refused(&answer, StatusCode::CONFLICT, "archived");

    // Its old conversations can still be read.
    assert_eq!(server.messages(&conversation).await, before);
    let (status, conversations) = server.get(&list).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(conversations.as_array().unwrap().len(), 1);

    let restore = format!("/api/agents/{}/restore", server.agent_id);
    assert_eq!(server.post(&restore).await.0, StatusCode::OK);
    assert_eq!(server.ask(&conversation, "ok").await["state"], "done");
}

// Titles

#[tokio::test]
async fn a_title_is_saved_and_removed() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.ask(&conversation, "How is it? ok").await;
    let newer = server.conversation().await;
    let mut events = server.events().await;

    let (status, named) = server.title(&conversation, json!("The site")).await;

    assert_eq!(status, StatusCode::OK, "{named}");
    let changed = json!({ "type": "conversation.changed", "agent_id": server.agent_id });
    assert_eq!(events.next_of("conversation.changed").await, changed);
    assert_eq!(named["title"], "The site");
    assert_eq!(named["preview"], "How is it? ok");
    // In the same order as before.
    let list = server.list().await;
    assert_eq!(list[0]["id"], newer.as_str());
    assert_eq!(list[0]["title"], Value::Null);
    assert_eq!(list[1], named);

    for none in [json!(null), json!(""), json!(" \n ")] {
        assert_eq!(
            server.title(&conversation, json!("Again")).await.1["title"],
            "Again"
        );
        let (status, unnamed) = server.title(&conversation, none).await;
        assert_eq!(status, StatusCode::OK, "{unnamed}");
        assert_eq!(unnamed["title"], Value::Null);
        assert_eq!(unnamed["preview"], "How is it? ok");
        assert_eq!(server.list().await[1], unnamed);
    }
    let answer = server.title("nothing", json!("The site")).await;
    assert_refused(&answer, StatusCode::NOT_FOUND, "not_found");
}

#[tokio::test]
async fn the_agent_does_not_get_the_title() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.title(&conversation, json!("Hidden words")).await;
    server.script(&format!("cat >/work/stdin; {OK}"));

    server.ask(&conversation, "Hello").await;

    for name in ["stdin", "arguments", "agents.json", "environment"] {
        let given = fs::read_to_string(server.work(&server.agent_id, name)).unwrap();
        assert!(!given.contains("Hidden"), "{name}");
    }
}

#[tokio::test]
async fn a_title_is_one_line() {
    let server = start().await;
    let conversation = server.conversation().await;
    for (typed, saved) in [
        (
            "  The \r\n\n site\tof  the\u{2028}shop ",
            "The site of the shop",
        ),
        ("Tienda 🛒 é", "Tienda 🛒 é"),
        ("<b>x</b>", "<b>x</b>"),
    ] {
        let (status, named) = server.title(&conversation, json!(typed)).await;
        assert_eq!(status, StatusCode::OK, "{named}");
        assert_eq!(named["title"], saved);
        // Before the first message, too.
        assert_eq!(named["preview"], "");
    }
}

#[tokio::test]
async fn a_title_that_is_too_long_is_refused() {
    let server = start().await;
    let conversation = server.conversation().await;
    // Counted in characters, and only after the spaces are gone.
    let longest = "🛒é".repeat(50);
    let typed = format!("  {}  ", longest.replacen('é', "é \n ", 1));
    let (status, named) = server.title(&conversation, json!(longest)).await;
    assert_eq!((status, text(&named["title"])), (StatusCode::OK, longest));

    let invalid = StatusCode::UNPROCESSABLE_ENTITY;
    // Together with the space that stays, this one has 101.
    for title in [json!("é".repeat(101)), json!(typed), json!(5)] {
        let answer = server.title(&conversation, title).await;
        assert_refused(&answer, invalid, "invalid_title");
    }
    // It must be there: something else must not remove a title.
    let path = format!("/api/conversations/{conversation}/title");
    let body = Some(json!({ "name": null }));
    let answer = server.send(Method::PUT, &path, body).await;
    assert_refused(&answer, invalid, "invalid_title");
    assert_eq!(server.list().await, [named]);
}

// Deleting

#[tokio::test]
async fn a_deleted_conversation_leaves_no_text_behind() {
    let server = start().await;
    let conversation = server.conversation().await;
    let reply = "sed 's/The site/The secret-4/' /work/fixtures/ok.jsonl";
    server.script(&format!("{KEEP}\n{reply}"));
    server.ask(&conversation, "secret-1").await;
    server.ask(&conversation, &"secret-2 ".repeat(2000)).await;
    server
        .title(&conversation, json!("Title with secret-3"))
        .await;
    let (_, session) = server.session();
    // What is only there because of the test.
    server.no_script();
    fs::remove_file(server.work(&server.agent_id, "arguments")).unwrap();
    assert_eq!(server.files_of(&session).len(), 2);
    for secret in ["secret-1", "secret-2", "secret-3", "secret-4"] {
        assert!(!server.files_with(secret).is_empty(), "{secret}");
    }
    let mut events = server.events().await;

    let answer = server.delete(&conversation).await;

    assert_eq!(answer, (StatusCode::NO_CONTENT, Value::Null));
    let changed = json!({ "type": "conversation.changed", "agent_id": server.agent_id });
    assert_eq!(events.next_of("conversation.changed").await, changed);
    // Without the hyphen, it is also a word of the database.
    assert_eq!(server.files_with("secret-"), Vec::<PathBuf>::new());
    assert_eq!(server.files_with(&session), Vec::<PathBuf>::new());
    assert_eq!(server.list().await, Vec::<Value>::new());
    assert_eq!(server.stored_messages().await, 0);
    let path = format!("/api/conversations/{conversation}/messages");
    let missing = StatusCode::NOT_FOUND;
    assert_refused(&server.get(&path).await, missing, "not_found");
    assert_refused(&server.delete(&conversation).await, missing, "not_found");
    let answer = server.try_say(&conversation, "ok").await;
    assert_refused(&answer, missing, "not_found");
}

#[tokio::test]
async fn the_files_of_a_lost_session_go_too() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.script(&format!("{KEEP}\n{OK}"));
    server.ask(&conversation, "secret-1").await;
    let (_, lost) = server.session();
    // Such as after a loss of power: Claude Code does not find a session in a file
    // that is not whole, but the text is still in it.
    server.script(&format!("{NO_SESSION}\n{KEEP}\n{OK}"));
    server.ask(&conversation, "secret-2").await;

    let (_, session) = server.session();
    assert_ne!(session, lost);
    assert_eq!(server.files_of(&lost), Vec::<String>::new());
    assert_eq!(server.files_of(&session).len(), 2);
    server.no_script();

    let deleted = server.delete(&conversation).await;
    assert_eq!(deleted.0, StatusCode::NO_CONTENT, "{}", deleted.1);
    assert_eq!(server.files_with("secret-"), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn a_lost_session_is_not_forgotten_while_its_files_stay() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.script(&format!("{KEEP}\n{OK}"));
    server.ask(&conversation, "secret-1").await;
    let (_, lost) = server.session();
    server.script(&format!("{NO_SESSION}\n{KEEP}\n{OK}"));
    let elsewhere = in_the_way(&server);

    let reply = server.ask(&conversation, "Go on").await;

    assert_eq!(reply["state"], "failed");
    let error = text(&reply["error"]);
    assert!(error.contains("cannot remove"), "{error}");

    // Once it works again, everything goes on by itself.
    out_of_the_way(&server, elsewhere);
    assert_eq!(server.ask(&conversation, "Go on").await["state"], "done");
    assert_eq!(server.files_of(&lost), Vec::<String>::new());
}

/// Puts a link in the place of the folder with the sessions. Returns where that
/// is now.
fn in_the_way(server: &Server) -> PathBuf {
    let sessions = server.sessions();
    let elsewhere = server.app.config.data_dir.parent().unwrap().join("else");
    fs::rename(&sessions, &elsewhere).unwrap();
    symlink(&elsewhere, &sessions).unwrap();
    elsewhere
}

fn out_of_the_way(server: &Server, elsewhere: PathBuf) {
    fs::remove_file(server.sessions()).unwrap();
    fs::rename(elsewhere, server.sessions()).unwrap();
}

#[tokio::test]
async fn deleting_a_conversation_keeps_the_notes_and_the_other_conversations() {
    let server = start().await;
    server.script(&format!("{KEEP}\n{OK}"));
    let mut conversations = Vec::new();
    for number in 0..3 {
        let conversation = server.conversation().await;
        let message = format!("Message {number}");
        server.ask(&conversation, &message).await;
        conversations.push((conversation, server.session().1, message));
    }
    let section = Section::Agent(server.agent_id.clone());
    for body in ["Message 1 said so", "It is up"] {
        notes::add(&server.app, &section, body).await.unwrap();
    }

    let deleted = server.delete(&conversations[1].0).await;

    assert_eq!(deleted.0, StatusCode::NO_CONTENT, "{}", deleted.1);
    let ids: Vec<_> = server.list().await.iter().map(|c| text(&c["id"])).collect();
    assert_eq!(
        ids,
        [conversations[2].0.clone(), conversations[0].0.clone()]
    );
    let (_, notes) = server
        .get(&format!("/api/agents/{}/notes", server.agent_id))
        .await;
    assert_eq!(notes.as_array().unwrap().len(), 2);
    for number in [0, 2] {
        let (conversation, session, message) = &conversations[number];
        assert_eq!(server.messages(conversation).await[0]["body"], **message);
        assert_eq!(server.files_of(session).len(), 2);
        // It goes on where it was.
        assert_eq!(server.ask(conversation, "And now?").await["state"], "done");
        assert_eq!(server.session(), ("--resume".to_owned(), session.clone()));
    }
}

#[tokio::test]
async fn conversations_without_files_can_be_deleted() {
    let server = start().await;
    // Without a message, and so without a session.
    let empty = server.conversation().await;
    // The files are gone already.
    let gone = server.conversation().await;
    server.ask(&gone, "ok").await;
    // And so is the folder of the agent.
    let last = server.conversation().await;
    server.ask(&last, "ok").await;

    for conversation in [&empty, &gone] {
        let deleted = server.delete(conversation).await;
        assert_eq!(deleted.0, StatusCode::NO_CONTENT, "{}", deleted.1);
    }
    fs::remove_dir_all(server.work(&server.agent_id, "..")).unwrap();
    let deleted = server.delete(&last).await;

    assert_eq!(deleted.0, StatusCode::NO_CONTENT, "{}", deleted.1);
    assert_eq!(server.list().await, Vec::<Value>::new());
}

#[tokio::test]
async fn a_conversation_with_a_running_reply_is_not_deleted() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.script(&format!("{KEEP}\n{HANG}"));
    server.say(&conversation, "Hello").await;
    server.begun(&conversation, "Let me look.").await;

    let answer = server.delete(&conversation).await;

    assert_refused(&answer, StatusCode::CONFLICT, "busy");
    let (_, session) = server.session();
    assert_eq!(server.files_of(&session).len(), 2);
    assert_eq!(server.messages(&conversation).await.len(), 2);

    // Renaming does not disturb the reply.
    let named = server.title(&conversation, json!("The site")).await;
    assert_eq!(named.0, StatusCode::OK, "{}", named.1);
    server.stop(&conversation).await;
    server.ended(&conversation).await;
    let deleted = server.delete(&conversation).await;
    assert_eq!(deleted.0, StatusCode::NO_CONTENT, "{}", deleted.1);
    assert_eq!(server.files_of(&session), Vec::<String>::new());
}

#[tokio::test]
async fn a_change_is_announced_even_if_nobody_waits_for_it() {
    let server = start().await;
    let (app, conversation) = (&server.app, server.conversation().await);
    let mut events = app.events.subscribe();
    // As when the browser is closed: the request ends while it waits for the
    // database.
    let renamed = chat::rename(app, &conversation, Some("The site"));
    drop(renamed.now_or_never());
    announced(&mut events, &server.agent_id).await;
    assert_eq!(server.list().await[0]["title"], "The site");

    let deleted = chat::delete(app, &conversation);
    drop(deleted.now_or_never());
    announced(&mut events, &server.agent_id).await;
    assert_eq!(server.list().await, Vec::<Value>::new());
}

/// Waits until the page is told of a change to the conversations of this agent.
async fn announced(events: &mut Receiver<Event>, agent: &str) {
    let event = timeout(PATIENCE, events.recv()).await.unwrap().unwrap();
    assert!(matches!(event, Event::ConversationChanged { agent_id } if agent_id == agent));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_sent_while_it_is_deleted_does_not_bring_it_back() {
    let server = start().await;
    let (mut deleted, mut sent) = (0, 0);
    // How many microseconds after the message the deletion begins, or before it.
    // The one that was too late begins earlier the next time, in steps that get
    // smaller around the moment when both are equally fast. So both come first at
    // times, however slow the computer is.
    let (mut later, mut step) = (0_i64, 400);
    let mut last = None;
    let wait = async |microseconds: i64| {
        // Not the timer of the runtime, which only knows milliseconds.
        let time = Duration::from_micros(microseconds.max(0) as u64);
        let waited = spawn_blocking(move || std::thread::sleep(time));
        waited.await.unwrap();
    };
    for _ in 0..40 {
        server.script(&format!("{KEEP}\n{OK}"));
        let conversation = server.conversation().await;
        server.ask(&conversation, "Hello").await;
        let (_, session) = server.session();

        let (answer, deletion) = tokio::join!(
            async {
                wait(-later).await;
                server.try_say(&conversation, "Again").await
            },
            async {
                wait(later).await;
                server.delete(&conversation).await
            },
        );

        if deletion.0 == StatusCode::NO_CONTENT {
            deleted += 1;
            assert_refused(&answer, StatusCode::NOT_FOUND, "not_found");
            // Nothing is on its way that would write them again.
            sleep(Duration::from_millis(50)).await;
            assert_eq!(server.files_of(&session), Vec::<String>::new());
            assert_eq!(server.session(), ("--session-id".to_owned(), session));
        } else {
            sent += 1;
            assert_refused(&deletion, StatusCode::CONFLICT, "busy");
            assert_eq!(answer.0, StatusCode::ACCEPTED, "{}", answer.1);
            assert_eq!(server.ended(&conversation).await.len(), 4);
            let deletion = server.delete(&conversation).await;
            assert_eq!(deletion.0, StatusCode::NO_CONTENT, "{}", deletion.1);
        }
        assert_eq!(server.stored_messages().await, 0);

        let first = deletion.0 == StatusCode::NO_CONTENT;
        let again = last.replace(first) == Some(first);
        step = if again { step * 2 } else { (step / 4).max(25) };
        later += if first { step } else { -step };
    }
    assert!(deleted > 0 && sent > 0, "{deleted} deleted, {sent} sent");
}

#[tokio::test]
async fn a_failure_with_the_files_keeps_the_conversation() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.script(&format!("{KEEP}\n{OK}"));
    server.ask(&conversation, "Hello").await;
    server.title(&conversation, json!("The site")).await;
    let (_, session) = server.session();
    let before = (server.list().await, server.messages(&conversation).await);

    // A link is not followed, because the agent may have put it there.
    let elsewhere = in_the_way(&server);
    let answer = server.delete(&conversation).await;

    assert_refused(&answer, StatusCode::INTERNAL_SERVER_ERROR, "internal");
    let after = (server.list().await, server.messages(&conversation).await);
    assert_eq!(after, before);
    assert_eq!(server.files_of(&session).len(), 2);

    out_of_the_way(&server, elsewhere);
    let deleted = server.delete(&conversation).await;
    assert_eq!(deleted.0, StatusCode::NO_CONTENT, "{}", deleted.1);
    assert_eq!(server.files_of(&session), Vec::<String>::new());
}

#[tokio::test]
async fn deleting_follows_no_link_and_leaves_other_paths_alone() {
    let server = start().await;
    server.script(&format!("{KEEP}\n{OK}"));
    let outside = server.app.config.data_dir.parent().unwrap().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("file"), "Mine.").unwrap();
    let conversation = server.conversation().await;
    server.ask(&conversation, "Hello").await;
    let (_, session) = server.session();
    let file = server.sessions().join(format!("{session}.jsonl"));
    let folder = server.sessions().join(&session);
    fs::remove_file(&file).unwrap();
    symlink(outside.join("file"), &file).unwrap();
    fs::remove_dir_all(&folder).unwrap();
    symlink(&outside, &folder).unwrap();

    let deleted = server.delete(&conversation).await;

    assert_eq!(deleted.0, StatusCode::NO_CONTENT, "{}", deleted.1);
    assert_eq!(server.files_of(&session), Vec::<String>::new());
    assert_eq!(fs::read_to_string(outside.join("file")).unwrap(), "Mine.");

    // Only a session id becomes a path.
    let conversation = server.conversation().await;
    let mine = server.sessions().join("../mine.jsonl");
    fs::write(&mine, "Mine.").unwrap();
    server
        .execute("UPDATE conversations SET claude_session_id = '../mine'")
        .await;
    let answer = server.delete(&conversation).await;
    assert_refused(&answer, StatusCode::INTERNAL_SERVER_ERROR, "internal");
    assert!(mine.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn several_deletions_at_the_same_moment_work() {
    let server = start().await;
    server.script(&format!("{KEEP}\n{OK}"));
    let mut conversations = Vec::new();
    for _ in 0..6 {
        let conversation = server.conversation().await;
        server.ask(&conversation, "Hello").await;
        conversations.push(conversation);
    }

    // Each one from two tabs.
    let twice = conversations.iter().chain(&conversations);
    let answers = join_all(twice.map(|conversation| server.delete(conversation))).await;

    for (first, second) in answers[..6].iter().zip(&answers[6..]) {
        let (done, late) = if first.0 == StatusCode::NO_CONTENT {
            (first, second)
        } else {
            (second, first)
        };
        assert_eq!(done.0, StatusCode::NO_CONTENT, "{}", done.1);
        assert_refused(late, StatusCode::NOT_FOUND, "not_found");
    }
    assert_eq!(server.list().await, Vec::<Value>::new());
    assert_eq!(fs::read_dir(server.sessions()).unwrap().count(), 0);
}

#[tokio::test]
async fn conversations_of_an_archived_agent_are_not_renamed_or_deleted() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.ask(&conversation, "ok").await;
    server.title(&conversation, json!("The site")).await;
    let before = (server.list().await, server.messages(&conversation).await);
    let archive = format!("/api/agents/{}/archive", server.agent_id);
    assert_eq!(server.post(&archive).await.0, StatusCode::OK);

    for answer in [
        server.title(&conversation, json!("Another")).await,
        server.title(&conversation, json!(null)).await,
        server.delete(&conversation).await,
    ] {
        assert_refused(&answer, StatusCode::CONFLICT, "archived");
        let message = text(&answer.1["message"]);
        assert!(message.starts_with("Restore this agent"), "{message}");
        assert!(message.contains("conversations"), "{message}");
    }
    let after = (server.list().await, server.messages(&conversation).await);
    assert_eq!(after, before);
}

// Decisions that the tests above do not cover.

#[tokio::test]
async fn conversations_are_listed_with_a_preview() {
    let server = start().await;
    let list = Server::conversations(&server.agent_id);
    assert_eq!(server.get(&list).await, (StatusCode::OK, json!([])));

    let (status, first) = server.post(&list).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(first["preview"], "");
    assert!(text(&first["created_at"]).ends_with('Z'), "{first}");
    let (_, second) = server.post(&list).await;
    let (_, third) = server.post(&list).await;
    let (first, second, third) = (&first["id"], &second["id"], &third["id"]);
    let long = "é".repeat(150);
    server
        .ask(&text(first), "  One\r\n\n two\tthree ok\n")
        .await;
    server.ask(&text(first), "Not this one").await;
    server.ask(&text(third), &format!("ok {long}")).await;
    // Of another agent.
    let other = server.create_agent("other").await;
    server.conversation_with(&other).await;

    let (status, conversations) = server.get(&list).await;

    assert_eq!(status, StatusCode::OK);
    let conversations: Vec<_> = conversations
        .as_array()
        .unwrap()
        .iter()
        .map(|conversation| (&conversation["id"], text(&conversation["preview"])))
        .collect();
    let long = format!("ok {}", "é".repeat(97));
    let expected = [
        (third, long),
        (second, String::new()),
        (first, "One two three ok".to_owned()),
    ];
    assert_eq!(conversations, expected);

    let unknown = Server::conversations("nobody");
    let answer = server.get(&unknown).await;
    assert_refused(&answer, StatusCode::NOT_FOUND, "not_found");
    let answer = server.post(&unknown).await;
    assert_refused(&answer, StatusCode::NOT_FOUND, "not_found");
    let answer = server.get("/api/conversations/nothing/messages").await;
    assert_refused(&answer, StatusCode::NOT_FOUND, "not_found");
}

#[tokio::test]
async fn the_complete_reply_is_stored_and_not_the_preview() {
    let server = start().await;
    let conversation = server.conversation().await;
    let mut events = server.events().await;

    let id = server.say(&conversation, "broken").await;

    let mut page = Page::new(&json!(""));
    loop {
        let event = events.next().await;
        if event["type"] == "chat.ended" {
            let expected = json!({
                "type": "chat.ended",
                "conversation_id": conversation,
                "message_id": id,
            });
            assert_eq!(event, expected);
            break;
        }
        if event["type"] == "chat.delta" {
            assert_eq!(event["conversation_id"], conversation.as_str());
            assert_eq!(event["message_id"], id.as_str());
            page.add(&event);
        }
    }
    assert_eq!(page.text(), "Hello wor\n\nHello wor");
    let messages = server.messages(&conversation).await;
    let complete = "Hello world, this is the complete reply.";
    assert_eq!(summary(&messages)[1], ("agent", complete, "done"));
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_text_and_live_parts_fit_together_at_every_moment() {
    let server = start().await;
    let conversation = server.conversation().await;
    let parts: Vec<String> = (0..150)
        .map(|number| format!("{number} é 😀 👩‍👩‍👧 \n"))
        .collect();
    let script: Vec<String> = parts
        .iter()
        .map(|text| format!("{}; sleep 0.005", part(text)))
        .collect();
    server.script(&format!("{}\n{FOREVER}", script.join("\n")));
    server.say(&conversation, "Count").await;

    // Pages that are opened one after the other during the reply.
    let mut pages = Vec::new();
    loop {
        let events = server.events().await;
        let reply = server.messages(&conversation).await.pop().unwrap();
        assert_eq!(reply["state"], "streaming");
        let body = text(&reply["body"]);
        pages.push((events, Page::new(&reply["body"])));
        if body.contains("\n120 ") {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert!(pages.len() > 5, "only {} pages", pages.len());
    let begun: Vec<usize> = pages.iter().map(|(_, page)| page.0.len()).collect();
    assert!(begun.last() > begun.first(), "{begun:?}");

    for (mut events, mut page) in pages {
        while !page.text().contains("\n149 ") {
            page.add(&events.next_of("chat.delta").await);
        }
        assert_eq!(page.text(), parts.concat());
    }
    server.stop(&conversation).await;
    let reply = server.ended(&conversation).await.pop().unwrap();
    assert_eq!(reply["body"], parts.concat());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_is_announced_when_everything_is_ready() {
    let server = start().await;
    let conversation = server.conversation().await;
    let mut events = server.events().await;
    for _ in 0..5 {
        let id = server.say(&conversation, "ok").await;
        assert_eq!(events.next_of("chat.ended").await["message_id"], id);

        // At once, and not only after a while.
        let reply = server.messages(&conversation).await.pop().unwrap();
        assert_eq!(reply["id"], id);
        assert_eq!(reply["state"], "done");
        assert_eq!(reply["body"], "The site is up.");
        let failed = server.say(&conversation, "crash").await;
        assert_eq!(events.next_of("chat.ended").await["message_id"], failed);
    }
}

#[tokio::test]
async fn the_notice_stands_before_the_new_reply() {
    let server = start().await;
    let conversation = server.conversation().await;
    server.ask(&conversation, "ok").await;
    // Messages of another conversation come in between.
    let other = server.conversation().await;
    server.ask(&other, "ok").await;
    server.script(&format!("{NO_SESSION}\n{HANG}"));

    let id = server.say(&conversation, "Go on").await;
    let live = server.begun(&conversation, "Let me look.").await;
    let expected = |state| {
        [
            ("operator", "ok", "done"),
            ("agent", "The site is up.", "done"),
            ("operator", "Go on", "done"),
            ("system", LOST_CONTEXT, "done"),
            ("agent", "Let me look.", state),
        ]
    };
    assert_eq!(summary(&live), expected("streaming"));
    assert_eq!(live[4]["id"], id.as_str());
    assert_eq!(live[3]["error"], Value::Null);

    // The second attempt listens to the same stop.
    server.stop(&conversation).await;
    let ended = server.ended(&conversation).await;
    assert_eq!(summary(&ended), expected("stopped"));
    assert_eq!(server.messages_after_restart(&conversation).await, ended);
    assert_eq!(server.messages(&other).await.len(), 2);
}

#[tokio::test]
async fn a_second_attempt_does_not_get_more_time() {
    let limit = Duration::from_secs(3);
    let server = start_with(Chats::with_times(limit, limit, SAVE_EVERY)).await;
    let conversation = server.conversation().await;
    server.ask(&conversation, "ok").await;
    server.script(&format!("sleep 2; {NO_SESSION}\n{HANG}"));
    let start = Instant::now();

    // The first attempt takes two seconds, so one is left.
    let reply = server.ask(&conversation, "Go on").await;

    let took = start.elapsed();
    assert!((2900..4500).contains(&took.as_millis()), "{took:?}");
    assert_eq!(reply["state"], "failed");
    // The limit of the reply, and not what was left of it.
    let reason = "The reply took longer than 3 seconds and was stopped.";
    assert_eq!(reply["error"], reason);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_one_of_several_messages_at_the_same_moment_is_accepted() {
    let server = start().await;
    server.script(HANG);
    for _ in 0..5 {
        let conversation = server.conversation().await;
        let before = server.stored_messages().await;

        let messages = (0..8).map(|_| server.try_say(&conversation, "Hello"));
        let (accepted, refused): (Vec<_>, Vec<_>) = join_all(messages)
            .await
            .into_iter()
            .partition(|(status, _)| *status == StatusCode::ACCEPTED);

        assert_eq!(accepted.len(), 1, "{accepted:?}");
        for answer in &refused {
            assert_refused(answer, StatusCode::CONFLICT, "busy");
        }
        assert_eq!(server.stored_messages().await, before + 2);
        server.stop(&conversation).await;
        server.ended(&conversation).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn four_replies_can_run_together() {
    let server = start().await;
    server.script(HANG);
    let mut conversations = Vec::new();
    for _ in 0..8 {
        conversations.push(server.conversation().await);
    }

    // Together, so that the limit has to hold at the same moment too.
    let messages = conversations.iter().map(|id| server.try_say(id, "Hello"));
    let answers = join_all(messages).await;

    let mut running = Vec::new();
    let mut waiting = Vec::new();
    for (conversation, answer) in conversations.iter().zip(&answers) {
        if answer.0 == StatusCode::ACCEPTED {
            running.push(conversation);
        } else {
            assert_refused(answer, StatusCode::TOO_MANY_REQUESTS, "too_many_replies");
            assert_eq!(server.messages(conversation).await, Vec::<Value>::new());
            waiting.push(conversation);
        }
    }
    assert_eq!(running.len(), 4);
    for conversation in &running {
        server.begun(conversation, "Let me look.").await;
        let answer = server.try_say(conversation, "Hello").await;
        assert_refused(&answer, StatusCode::CONFLICT, "busy");
    }

    server.stop(running[0]).await;
    server.ended(running[0]).await;
    server.say(waiting[0], "Hello").await;
    let answer = server.try_say(waiting[1], "Hello").await;
    assert_refused(&answer, StatusCode::TOO_MANY_REQUESTS, "too_many_replies");
}

#[tokio::test]
async fn refused_messages_store_nothing() {
    let server = start().await;
    let conversation = server.conversation().await;

    let answer = server.try_say("nothing", "ok").await;
    assert_refused(&answer, StatusCode::NOT_FOUND, "not_found");
    let too_long = "é".repeat(20_001);
    for text in ["", " \r\n\t", &too_long] {
        let answer = server.try_say(&conversation, text).await;
        assert_refused(&answer, StatusCode::UNPROCESSABLE_ENTITY, "invalid_message");
    }
    let path = format!("/api/conversations/{conversation}/messages");
    let body = Some(json!({ "message": "ok" }));
    let answer = server.send(Method::POST, &path, body).await;
    assert_refused(&answer, StatusCode::UNPROCESSABLE_ENTITY, "invalid_message");
    let request = server.client.post(format!("{}{path}", server.url));
    let request = request.header(COOKIE, &server.cookie);
    let request = request.header(CONTENT_TYPE, "application/json").body("{");
    assert_eq!(
        request.send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );

    let file = server.app.config.agents_dir.join("webmaster.md");
    let role = fs::read_to_string(&file).unwrap();
    fs::write(&file, "No header").unwrap();
    let answer = server.try_say(&conversation, "ok").await;
    assert_refused(&answer, StatusCode::UNPROCESSABLE_ENTITY, "invalid_role");
    fs::write(&file, role).unwrap();

    assert_eq!(server.stored_messages().await, 0);
    let sessions = "SELECT count(claude_session_id) FROM conversations";
    assert_eq!(server.number(sessions).await, 0);
    // None of this keeps the conversation busy, and the limit counts characters.
    let longest = format!("ok {}", "é".repeat(19_997));
    assert_eq!(server.ask(&conversation, &longest).await["state"], "done");
}

#[tokio::test]
async fn archiving_stops_the_replies_of_the_agent() {
    let server = start().await;
    let other = server.create_agent("other").await;
    let mine = [server.conversation().await, server.conversation().await];
    let of_other = server.conversation_with(&other).await;
    for conversation in mine.iter().chain([&of_other]) {
        server.say(conversation, "hang").await;
        server.begun(conversation, "Let me look.").await;
    }

    let archive = format!("/api/agents/{}/archive", server.agent_id);
    assert_eq!(server.post(&archive).await.0, StatusCode::OK);

    for conversation in &mine {
        let messages = server.ended(conversation).await;
        let stopped = ("agent", "Let me look.", "stopped");
        assert_eq!(summary(&messages)[1], stopped);
    }
    let messages = server.messages(&of_other).await;
    assert_eq!(messages[1]["state"], "streaming");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_reply_begins_while_its_agent_is_archived() {
    let server = start().await;
    server.script(HANG);
    let archive = format!("/api/agents/{}/archive", server.agent_id);
    let restore = format!("/api/agents/{}/restore", server.agent_id);
    for _ in 0..20 {
        let conversation = server.conversation().await;

        let (answer, archived) = tokio::join!(
            server.try_say(&conversation, "Hello"),
            server.post(&archive)
        );

        assert_eq!(archived.0, StatusCode::OK);
        if answer.0 == StatusCode::ACCEPTED {
            let messages = server.ended(&conversation).await;
            assert_eq!(messages[1]["state"], "stopped");
        } else {
            assert_refused(&answer, StatusCode::CONFLICT, "archived");
            assert_eq!(server.messages(&conversation).await.len(), 0);
        }
        assert_eq!(server.post(&restore).await.0, StatusCode::OK);
    }
}

#[tokio::test]
async fn a_missing_token_is_explained() {
    let server = start().await;
    let conversation = server.conversation().await;
    let explanation = "There is no Claude token yet. Run `ai-agent-manager init` and enter one.";
    let token = server.app.config.claude_token_file();

    fs::write(&token, " \n").unwrap();
    let reply = server.ask(&conversation, "ok").await;
    assert_eq!(reply["state"], "failed");
    assert_eq!(reply["error"], explanation);

    fs::remove_file(&token).unwrap();
    let reply = server.ask(&conversation, "ok").await;
    assert_eq!(reply["error"], explanation);

    fs::write(&token, TOKEN).unwrap();
    assert_eq!(server.ask(&conversation, "ok").await["state"], "done");
}

#[tokio::test]
async fn the_error_of_a_failed_reply_is_a_sentence() {
    let server = start_with(Chats::with_times(
        Duration::from_secs(2),
        Duration::from_secs(2),
        SAVE_EVERY,
    ))
    .await;
    let conversation = server.conversation().await;

    let reply = server.ask(&conversation, "hang").await;
    assert_eq!(reply["state"], "failed");
    assert_eq!(reply["body"], "Let me look.");
    let reason = "The reply took longer than 2 seconds and was stopped.";
    assert_eq!(reply["error"], reason);

    let reply = server.ask(&conversation, "crash").await;
    assert_eq!(reply["state"], "failed");
    assert_eq!(reply["body"], "Let me look.");
    assert_eq!(
        reply["error"],
        "The reply ended unexpectedly: Error: refused with token [hidden]"
    );
}

#[tokio::test]
async fn partial_text_is_saved_but_not_all_the_time() {
    let every = Duration::from_millis(400);
    let server = start_with(Chats::with_times(PATIENCE, PATIENCE, every)).await;
    server
        .execute(
            "CREATE TABLE writes (body TEXT);
             CREATE TRIGGER count_writes AFTER UPDATE ON messages
             BEGIN INSERT INTO writes VALUES (NEW.body); END",
        )
        .await;
    let conversation = server.conversation().await;
    let step = format!("{}; sleep 0.02", part("Word. "));
    let script = format!("for i in {{1..60}}; do {step}; done; {FOREVER}");
    server.script(&script);
    let start = Instant::now();
    server.say(&conversation, "Hello").await;

    server.begun(&conversation, &"Word. ".repeat(60)).await;
    let saved = "SELECT max(length(body)) FROM messages WHERE state = 'streaming'";
    while server.number(saved).await < 60 * 6 {
        assert!(start.elapsed() < PATIENCE, "the text was not saved");
        sleep(Duration::from_millis(20)).await;
    }
    // Without new text, there is nothing to write.
    sleep(every * 2).await;

    let writes = server.number("SELECT count(*) FROM writes").await;
    let most = start.elapsed().as_millis() / every.as_millis();
    assert!((2..=most as i64).contains(&writes), "{writes} of {most}");
    server.stop(&conversation).await;
    server.ended(&conversation).await;
}

#[tokio::test]
async fn a_reply_that_cannot_be_stored_does_not_stay_busy() {
    let server = start().await;
    let conversation = server.conversation().await;
    let mut events = server.events().await;
    server
        .execute(
            "CREATE TRIGGER full BEFORE UPDATE ON messages
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
        )
        .await;

    let id = server.say(&conversation, "ok").await;
    assert_eq!(events.next_of("chat.ended").await["message_id"], id);

    let messages = server.messages(&conversation).await;
    assert_eq!(messages[1]["state"], "failed");
    let error = "The reply could not be saved.";
    assert_eq!(messages[1]["error"], error);

    server.execute("DROP TRIGGER full").await;
    assert_eq!(server.ask(&conversation, "ok").await["state"], "done");
    let messages = server.messages_after_restart(&conversation).await;
    assert_eq!(messages[1]["state"], "failed");
    assert_eq!(messages[1]["error"], error);
    let unfinished = "SELECT count(*) FROM messages WHERE state = 'streaming'";
    assert_eq!(server.number(unfinished).await, 0);
}

#[tokio::test]
async fn a_short_problem_of_the_database_does_not_lose_the_reply() {
    let every = Duration::from_secs(1);
    let server = start_with(Chats::with_times(PATIENCE, PATIENCE, every)).await;
    let conversation = server.conversation().await;
    server
        .execute(
            "CREATE TRIGGER full BEFORE UPDATE ON messages WHEN NEW.state = 'done'
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
        )
        .await;
    server.script(&format!("{OK}; touch /work/answered"));
    server.say(&conversation, "Hello").await;
    let answered = server.work(&server.agent_id, "answered");
    let start = Instant::now();
    while !answered.exists() {
        assert!(start.elapsed() < PATIENCE);
        sleep(Duration::from_millis(10)).await;
    }
    // By now it has failed once.
    sleep(every / 2).await;
    server.execute("DROP TRIGGER full").await;

    let messages = server.ended(&conversation).await;

    assert_eq!(summary(&messages)[1], ("agent", "The site is up.", "done"));
}

#[tokio::test]
async fn a_panic_ends_the_reply() {
    // No clock can hold this, so the task of the reply panics.
    let server = start_with(Chats::with_times(Duration::MAX, Duration::MAX, SAVE_EVERY)).await;
    let conversation = server.conversation().await;
    let mut events = server.events().await;
    for _ in 0..2 {
        let id = server.say(&conversation, "ok").await;
        assert_eq!(events.next_of("chat.ended").await["message_id"], id);

        let reply = server.messages(&conversation).await.pop().unwrap();
        assert_eq!(reply["state"], "failed");
        let error = text(&reply["error"]);
        assert!(error.starts_with("The reply ended unexpectedly"), "{error}");
    }
    assert_eq!(server.messages_after_restart(&conversation).await.len(), 4);
}

#[tokio::test]
async fn a_message_gets_its_reply_even_if_the_request_is_given_up() {
    let server = start().await;
    server.script(OK);
    let mut stored = 0;
    for step in 0..40 {
        let conversation = server.conversation().await;
        let patience = Duration::from_micros(50 * step);
        let sent = chat::send(&server.app, &conversation, "Hello".to_owned());
        let _ = timeout(patience, sent).await;
        // What was begun may still be on its way.
        sleep(Duration::from_millis(20)).await;

        if server.messages(&conversation).await.is_empty() {
            continue;
        }
        stored += 1;
        let messages = server.ended(&conversation).await;
        assert_eq!(summary(&messages)[1], ("agent", "The site is up.", "done"));
    }
    assert!(stored > 0, "no request came far enough");
}
