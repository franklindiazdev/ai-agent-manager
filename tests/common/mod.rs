//! What several test programs need: the app on a random port with a fake Claude Code,
//! and the lines that this one can write.

// No program uses all of it.
#![allow(dead_code)]

use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ai_agent_manager::access::{self, Internet, Site};
use ai_agent_manager::agents::role_file::RoleFile;
use ai_agent_manager::agents::store;
use ai_agent_manager::api::{App, router};
use ai_agent_manager::auth::set_password;
use ai_agent_manager::chat::Chats;
use ai_agent_manager::config::Config;
use ai_agent_manager::db::Db;
use ai_agent_manager::events::{Event, Events};
use ai_agent_manager::tools::Queues;
use reqwest::header::{COOKIE, SET_COOKIE};
use reqwest::{Client, Method, Response, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::broadcast::Receiver;
use tokio::time::{Instant, sleep, timeout};

pub mod browsers;
pub mod commands;
pub mod pages;
pub mod ssh;
pub mod tools;

pub const PASSWORD: &str = "correct horse";
pub const TOKEN: &str = "not-a-real-token-5f1c";
/// Far more than anything here needs, so that a test fails instead of hanging.
pub const PATIENCE: Duration = Duration::from_secs(30);
/// Between two writes of a partial text.
pub const SAVE_EVERY: Duration = Duration::from_millis(50);
/// For a script: waits for ever, without output.
pub const FOREVER: &str = "while :; do sleep 1; done";
/// For a script: a whole reply, "The site is up."
pub const OK: &str = "cat /work/fixtures/ok.jsonl";
/// For a script: "Let me look." and nothing more.
pub const HANG: &str = "cat /work/fixtures/hang.jsonl; while :; do sleep 1; done";

/// The router on a random port, logged in, with one agent whose Claude Code is
/// `tests/fake-claude`. Everything is in a temporary folder.
pub struct Server {
    pub app: App,
    pub url: String,
    pub client: Client,
    pub cookie: String,
    pub agent_id: String,
    _tmp: TempDir,
}

pub async fn start() -> Server {
    start_with(Chats::with_times(PATIENCE, PATIENCE, SAVE_EVERY)).await
}

pub async fn start_with(chats: Chats) -> Server {
    start_as(chats, |_| {}).await
}

/// `start_with`, for an app that `prepare` has changed.
pub async fn start_as(chats: Chats, prepare: impl FnOnce(&mut App)) -> Server {
    let tmp = TempDir::new().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let data_dir = tmp.path().join("data");
    fs::create_dir(&data_dir).unwrap();
    let db = Db::open(&data_dir.join("manager.db")).unwrap();
    set_password(&db, PASSWORD).await.unwrap();
    let mut app = App {
        config: Arc::new(Config {
            data_dir,
            home_dir: tmp.path().join("home"),
            home_link: None,
            path_dirs: Vec::new(),
            agents_dir: tmp.path().join("agents"),
            runtime_dir: tmp.path().join("run"),
            claude_bin: repository("tests/fake-claude"),
            self_bin: env!("CARGO_BIN_EXE_ai-agent-manager").into(),
            tpm: PathBuf::new(),
            obscura_bin: None,
            stealth: false,
            port,
            allowed_hosts: Vec::new(),
        }),
        db,
        events: Events::default(),
        chats,
        queues: Queues::default(),
        no_commands: Default::default(),
    };
    prepare(&mut app);
    fs::write(app.config.claude_token_file(), TOKEN).unwrap();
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
    let mut server = Server {
        app,
        url,
        client,
        cookie,
        agent_id: String::new(),
        _tmp: tmp,
    };
    server.agent_id = server.create_agent("webmaster").await;
    server
}

pub fn repository(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(path)
}

impl Server {
    pub async fn request(&self, method: Method, path: &str, body: Option<Value>) -> Response {
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.url))
            .header(COOKIE, &self.cookie);
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await.unwrap()
    }

    pub async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let response = self.request(method, path, body).await;
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    pub async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.send(Method::GET, path, None).await
    }

    pub async fn post(&self, path: &str) -> (StatusCode, Value) {
        self.send(Method::POST, path, None).await
    }

    /// An agent with the fixtures in its folder, because the sandbox does not
    /// see the repository.
    pub async fn create_agent(&self, name: &str) -> String {
        let role = RoleFile::new(name, "Looks after the site", None, "You are careful.\n");
        let id = store::create(&self.app, role.unwrap()).await.unwrap().id;
        let inside = self.work(&id, "fixtures");
        fs::create_dir_all(&inside).unwrap();
        for fixture in fs::read_dir(repository("tests/fixtures/stream")).unwrap() {
            let fixture = fixture.unwrap();
            fs::copy(fixture.path(), inside.join(fixture.file_name())).unwrap();
        }
        id
    }

    /// Something in the folder that is `/work` for this agent.
    pub fn work(&self, agent_id: &str, name: &str) -> PathBuf {
        let agents = self.app.config.data_dir.join("agents");
        agents.join(agent_id).join("work").join(name)
    }

    /// Makes the fake run this bash script instead of replaying a fixture.
    pub fn script(&self, script: &str) {
        fs::write(self.work(&self.agent_id, "script"), script).unwrap();
    }

    pub fn no_script(&self) {
        fs::remove_file(self.work(&self.agent_id, "script")).unwrap();
    }

    pub fn conversations(agent_id: &str) -> String {
        format!("/api/agents/{agent_id}/conversations")
    }

    pub async fn conversation_with(&self, agent_id: &str) -> String {
        let (status, created) = self.post(&Server::conversations(agent_id)).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        text(&created["id"])
    }

    pub async fn conversation(&self) -> String {
        self.conversation_with(&self.agent_id).await
    }

    pub async fn try_say(&self, conversation: &str, message: &str) -> (StatusCode, Value) {
        let path = format!("/api/conversations/{conversation}/messages");
        let body = json!({ "text": message });
        self.send(Method::POST, &path, Some(body)).await
    }

    /// Sends a message that is accepted. Returns the id of the reply.
    pub async fn say(&self, conversation: &str, message: &str) -> String {
        let (status, answer) = self.try_say(conversation, message).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
        text(&answer["message_id"])
    }

    pub async fn stop(&self, conversation: &str) {
        let path = format!("/api/conversations/{conversation}/stop");
        assert_eq!(self.post(&path).await.0, StatusCode::NO_CONTENT);
    }

    pub async fn messages(&self, conversation: &str) -> Vec<Value> {
        let path = format!("/api/conversations/{conversation}/messages");
        let (status, messages) = self.get(&path).await;
        assert_eq!(status, StatusCode::OK, "{messages}");
        messages.as_array().unwrap().clone()
    }

    /// Asks for the messages until the last one is as wanted.
    pub async fn wait(&self, conversation: &str, wanted: impl Fn(&Value) -> bool) -> Vec<Value> {
        let start = Instant::now();
        loop {
            let messages = self.messages(conversation).await;
            if messages.last().is_some_and(&wanted) {
                return messages;
            }
            assert!(start.elapsed() < PATIENCE, "it never came: {messages:#?}");
            sleep(Duration::from_millis(10)).await;
        }
    }

    /// The messages once the reply has ended.
    pub async fn ended(&self, conversation: &str) -> Vec<Value> {
        let ended = |message: &Value| message["state"] != "streaming";
        self.wait(conversation, ended).await
    }

    /// Sends a message and waits for the end of the reply, which is returned.
    pub async fn ask(&self, conversation: &str, message: &str) -> Value {
        self.say(conversation, message).await;
        self.ended(conversation).await.pop().unwrap()
    }

    /// Waits until the reply has begun with this text.
    pub async fn begun(&self, conversation: &str, text: &str) -> Vec<Value> {
        self.wait(conversation, |message| message["body"] == text)
            .await
    }

    pub async fn execute(&self, sql: &'static str) {
        let done = self.app.db.call(move |c| Ok(c.execute_batch(sql)?));
        done.await.unwrap();
    }

    pub async fn number(&self, sql: &'static str) -> i64 {
        let number = self
            .app
            .db
            .call(move |c| Ok(c.query_row(sql, [], |row| row.get(0))?));
        number.await.unwrap()
    }
}

/// A server with one conversation of its agent, which all of this is about.
pub struct Chat {
    server: Server,
    pub conversation: String,
}

impl Deref for Chat {
    type Target = Server;

    fn deref(&self) -> &Server {
        &self.server
    }
}

impl Chat {
    pub async fn start() -> Chat {
        Chat::with(start().await).await
    }

    pub async fn with(server: Server) -> Chat {
        let conversation = server.conversation().await;
        Chat {
            server,
            conversation,
        }
    }

    /// Something in the folder that is `/work` for the agent.
    pub fn work(&self, name: &str) -> PathBuf {
        self.server.work(&self.agent_id, name)
    }

    /// Lets the script go on that waits with `until`.
    pub fn go(&self, name: &str) {
        fs::write(self.work(name), "").unwrap();
    }

    /// Sends a message. Returns the id of the reply.
    pub async fn say(&self, message: &str) -> String {
        self.server.say(&self.conversation, message).await
    }

    pub async fn last(&self) -> Value {
        self.wait(|_| true).await
    }

    /// Asks for the reply until it is as wanted.
    pub async fn wait(&self, wanted: impl Fn(&Value) -> bool) -> Value {
        let messages = self.server.wait(&self.conversation, wanted);
        messages.await.pop().unwrap()
    }

    pub async fn begun(&self, text: &str) -> Value {
        self.wait(|reply| reply["body"] == text).await
    }

    pub async fn ended(&self) -> Value {
        self.wait(|reply| reply["state"] != "streaming").await
    }

    pub async fn stop(&self) {
        self.server.stop(&self.conversation).await;
    }

    pub async fn detail(&self, step: &Value) -> Value {
        let id = step["id"].as_str().unwrap();
        let (status, detail) = self.get(&format!("/api/steps/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        detail
    }

    pub async fn allow(&self, internet: Internet, commands: bool) {
        let mut access = access::get(&self.app, &self.agent_id).await.unwrap();
        access.internet = internet;
        access.commands = commands;
        access.sites = vec![Site::parse("example.com").unwrap()];
        let set = access::set(&self.app, &self.agent_id, access, false);
        set.await.unwrap();
    }
}

pub fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

/// The next event about a reply, except for its text.
pub async fn next(events: &mut Receiver<Event>) -> Value {
    loop {
        let event = timeout(PATIENCE, events.recv()).await;
        let event = serde_json::to_value(event.expect("no event came").unwrap()).unwrap();
        if ["chat.step", "chat.ended"].contains(&event["type"].as_str().unwrap()) {
            return event;
        }
    }
}

/// For a script: waits for `Chat::go`.
pub fn until(name: &str) -> String {
    format!("until [[ -f /work/{name} ]]; do sleep 0.02; done")
}

pub fn print(line: Value) -> String {
    format!("echo '{line}'")
}

/// For a script: the text goes on.
pub fn part(text: &str) -> String {
    let delta = json!({ "type": "text_delta", "text": text });
    let event = json!({ "type": "content_block_delta", "index": 0, "delta": delta });
    print(json!({ "type": "stream_event", "event": event }))
}

/// For a script: a complete block of the agent.
pub fn block(block: Value) -> String {
    print(json!({ "type": "assistant", "message": { "content": [block] } }))
}

/// For a script: the agent calls a tool.
pub fn calls(id: &str, name: &str, input: Value) -> String {
    block(json!({ "type": "tool_use", "id": id, "name": name, "input": input }))
}

/// For a script: what the tool answers.
pub fn returns(id: &str, failed: bool, content: &str) -> String {
    let result = json!({
        "type": "tool_result", "tool_use_id": id, "is_error": failed, "content": content,
    });
    print(json!({ "type": "user", "message": { "content": [result] } }))
}

/// For a script: the end of a reply that went well.
pub fn end() -> String {
    print(json!({ "type": "result", "is_error": false, "result": "" }))
}

/// One field of every step of a reply.
pub fn each<'a>(reply: &'a Value, field: &str) -> Vec<&'a Value> {
    let steps = reply["steps"].as_array().unwrap();
    steps.iter().map(|step| &step[field]).collect()
}
