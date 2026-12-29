use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::Arc;

use ai_agent_manager::agents::role_file::{RoleFile, content_hash};
use ai_agent_manager::agents::store::{self, AgentError};
use ai_agent_manager::api::{App, router};
use ai_agent_manager::auth::set_password;
use ai_agent_manager::chat::Chats;
use ai_agent_manager::config::Config;
use ai_agent_manager::db::Db;
use ai_agent_manager::events::Events;
use ai_agent_manager::tools::Queues;
use reqwest::header::{CONTENT_TYPE, COOKIE, SET_COOKIE};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;

const PASSWORD: &str = "correct horse";
const HANDWRITTEN: &str = "---\r\n# mine\r\nname: helper\r\ndescription: 'Helps'\r\ntools: [Read]\r\n---\r\n\r\nYou help.\r\n";

/// The router on a random port, logged in, with everything in a temporary folder.
struct Server {
    app: App,
    url: String,
    client: Client,
    cookie: String,
    tmp: TempDir,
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
            agents_dir: tmp.path().join("claude/agents"),
            claude_bin: tmp.path().join("claude-bin"),
            self_bin: env!("CARGO_BIN_EXE_ai-agent-manager").into(),
            tpm: PathBuf::new(),
            obscura_bin: None,
            stealth: false,
            runtime_dir: tmp.path().join("run"),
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
        tmp,
    }
}

impl Server {
    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut request = self
            .client
            .request(method, format!("{}{path}", self.url))
            .header(COOKIE, &self.cookie);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.send(Method::GET, path, None).await
    }

    async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.send(Method::POST, path, Some(body)).await
    }

    async fn create(&self, name: &str) -> Value {
        let (status, agent) = self.post("/api/agents", new_agent(name)).await;
        assert_eq!(status, StatusCode::CREATED, "{agent}");
        agent
    }

    async fn import(&self, name: &str) -> Value {
        let (status, agent) = self
            .post("/api/agents/import", json!({ "name": name }))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{agent}");
        agent
    }

    async fn put(
        &self,
        agent: &Value,
        description: &str,
        seen_hash: &Value,
    ) -> (StatusCode, Value) {
        let path = format!("/api/agents/{}", agent["id"].as_str().unwrap());
        let edit = json!({
            "description": description,
            "model": agent["model"],
            "body": agent["body"],
            "seen_hash": seen_hash,
        });
        self.send(Method::PUT, &path, Some(edit)).await
    }

    async fn action(&self, agent: &Value, action: &str) -> (StatusCode, Value) {
        let path = format!("/api/agents/{}/{action}", agent["id"].as_str().unwrap());
        self.send(Method::POST, &path, None).await
    }

    /// The agent as `GET /api/agents` lists it.
    async fn listed(&self, name: &str) -> Value {
        let (status, agents) = self.get("/api/agents").await;
        assert_eq!(status, StatusCode::OK);
        let agents = agents.as_array().unwrap();
        agents.iter().find(|a| a["name"] == name).unwrap().clone()
    }

    fn file(&self, name: &str) -> PathBuf {
        self.app.config.agents_dir.join(name)
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::create_dir_all(&self.app.config.agents_dir).unwrap();
        std::fs::write(self.file(name), text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.file(name)).unwrap()
    }

    fn file_names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.app.config.agents_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

fn new_agent(name: &str) -> Value {
    json!({
        "name": name,
        "description": "Looks after the website",
        "model": "sonnet",
        "body": "You look after the website.\n",
    })
}

fn mode(path: &std::path::Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn create_writes_the_file() {
    let server = start().await;
    let mut events = server.client.get(format!("{}/api/events", server.url));
    events = events.header(COOKIE, &server.cookie);
    let mut events = events.send().await.unwrap();

    let agent = server.create("webmaster").await;

    let text = server.read("webmaster.md");
    let role = RoleFile::parse(&text).unwrap();
    assert_eq!(role.name, "webmaster");
    assert_eq!(role.description, "Looks after the website");
    assert_eq!(role.model.as_deref(), Some("sonnet"));
    assert_eq!(role.body, "You look after the website.\n");
    assert_eq!(mode(&server.file("webmaster.md")), 0o600);
    assert_eq!(agent["state"], "active");
    assert_eq!(agent["role_hash"], content_hash(&text));
    assert_eq!(agent["changed_outside"], false);
    assert_eq!(server.listed("webmaster").await, agent);
    let mut event = String::new();
    while !event.contains("agent.changed") {
        let next = tokio::time::timeout(std::time::Duration::from_secs(5), events.chunk());
        let next = next.await.expect("no event in time").unwrap().unwrap();
        event = String::from_utf8(next.to_vec()).unwrap();
    }
    assert!(event.contains(agent["id"].as_str().unwrap()), "{event}");
}

#[tokio::test]
async fn create_never_replaces_a_file() {
    let server = start().await;
    server.write("helper.md", HANDWRITTEN);

    let (status, error) = server.post("/api/agents", new_agent("helper")).await;

    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "name_taken");
    assert!(
        error["message"].as_str().unwrap().contains("Import"),
        "{error}"
    );
    assert_eq!(server.read("helper.md"), HANDWRITTEN);
    assert_eq!(server.get("/api/agents").await.1, json!([]));
}

#[tokio::test]
async fn create_is_refused_when_another_file_declares_the_name() {
    let server = start().await;
    let other = HANDWRITTEN.replace("name: helper", "name: webmaster");
    server.write("web.md", &other);
    server.write("broken.md", "name: webmaster\n");

    let (status, error) = server.post("/api/agents", new_agent("webmaster")).await;

    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "name_taken");
    assert!(
        error["message"].as_str().unwrap().contains("web.md"),
        "{error}"
    );
    assert_eq!(server.file_names(), ["broken.md", "web.md"]);
    assert_eq!(server.read("web.md"), other);
    assert_eq!(server.get("/api/agents").await.1, json!([]));
}

#[tokio::test]
async fn import_is_refused_when_another_file_declares_the_name() {
    let server = start().await;
    let text = HANDWRITTEN.replace("name: helper", "name: webmaster");
    server.write("web.md", &text);
    server.write("webmaster.md", &text);

    let (status, error) = server
        .post("/api/agents/import", json!({ "name": "webmaster" }))
        .await;

    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "name_taken");
    assert!(
        error["message"].as_str().unwrap().contains("web.md"),
        "{error}"
    );
    assert_eq!(server.get("/api/agents").await.1, json!([]));
    // A file that cannot be parsed does not block anything.
    server.write("web.md", "name: webmaster\n");
    server.import("webmaster").await;
}

#[tokio::test]
async fn create_never_writes_through_a_dangling_link() {
    let server = start().await;
    std::fs::create_dir_all(&server.app.config.agents_dir).unwrap();
    let target = server.tmp.path().join("elsewhere.md");
    symlink(&target, server.file("helper.md")).unwrap();

    let (status, error) = server.post("/api/agents", new_agent("helper")).await;

    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert!(!target.exists());
}

#[tokio::test]
async fn invalid_roles_and_bodies_are_refused() {
    let server = start().await;

    for name in ["../escape", "plan", "A"] {
        let (status, error) = server.post("/api/agents", new_agent(name)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{name}: {error}");
        assert_eq!(error["code"], "invalid_role");
        let (status, error) = server
            .post("/api/agents/import", json!({ "name": name }))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{name}: {error}");
    }
    let response = server
        .client
        .post(format!("{}/api/agents", server.url))
        .header(COOKIE, &server.cookie)
        .header(CONTENT_TYPE, "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let (status, error) = server
        .post("/api/agents/import", json!({ "name": "nobody" }))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    let (status, error) = server
        .send(Method::POST, "/api/agents/nothing/archive", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["code"], "not_found");
    assert!(error["message"].is_string());
    assert!(!server.tmp.path().join("claude/escape.md").exists());
}

#[tokio::test]
async fn an_edit_keeps_unknown_fields_and_the_mode() {
    let server = start().await;
    server.write("helper.md", HANDWRITTEN);
    std::fs::set_permissions(server.file("helper.md"), PermissionsExt::from_mode(0o664)).unwrap();
    let agent = server.import("helper").await;

    let (status, saved) = server.put(&agent, "Helps more", &agent["role_hash"]).await;

    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["description"], "Helps more");
    let expected = HANDWRITTEN.replace("description: 'Helps'", "description: Helps more");
    assert_eq!(server.read("helper.md"), expected);
    assert_eq!(saved["role_hash"], content_hash(&expected));
    assert_eq!(mode(&server.file("helper.md")), 0o664);
    assert_eq!(server.file_names(), ["helper.md"]);
}

#[tokio::test]
async fn effort_goes_from_the_form_to_the_file_and_back() {
    let server = start().await;
    let mut new = new_agent("webmaster");
    new["effort"] = json!("xhigh");

    let (status, agent) = server.post("/api/agents", new).await;

    assert_eq!(status, StatusCode::CREATED, "{agent}");
    assert_eq!(agent["effort"], "xhigh");
    let created = server.read("webmaster.md");
    let lines = "model: sonnet\neffort: xhigh\n---\n";
    assert!(created.contains(lines), "{created}");
    assert_eq!(server.listed("webmaster").await, agent);

    let path = format!("/api/agents/{}", agent["id"].as_str().unwrap());
    let edit = |effort: Value, seen_hash: &Value| {
        let mut edit = new_agent("webmaster");
        edit["effort"] = effort;
        edit["seen_hash"] = seen_hash.clone();
        server.send(Method::PUT, &path, Some(edit))
    };
    let (status, saved) = edit(json!("max"), &agent["role_hash"]).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["effort"], "max");
    assert_eq!(server.read("webmaster.md"), created.replace("xhigh", "max"));
    let (status, saved) = edit(Value::Null, &saved["role_hash"]).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["effort"], Value::Null);
    let without = created.replace("effort: xhigh\n", "");
    assert_eq!(server.read("webmaster.md"), without);
    let (status, error) = edit(json!("low\nhigh"), &saved["role_hash"]).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert_eq!(error["code"], "invalid_role");

    // Changed outside, and nothing else.
    server.write("webmaster.md", &created);
    assert_eq!(server.listed("webmaster").await["changed_outside"], true);
    let (status, held) = edit(json!("low"), &saved["role_hash"]).await;
    assert_eq!(status, StatusCode::CONFLICT, "{held}");
    assert_eq!(held["role"]["effort"], "xhigh");
    assert_eq!(server.read("webmaster.md"), created);
}

/// A page that was open during an update of the app does not know the effort.
#[tokio::test]
async fn an_edit_that_does_not_name_the_effort_keeps_it() {
    let server = start().await;
    for (name, effort) in [("helper", "high"), ("other", "[a, b] # mine")] {
        let text = HANDWRITTEN.replace("tools:", &format!("effort: {effort}\r\ntools:"));
        let text = text.replace("name: helper", &format!("name: {name}"));
        let file = format!("{name}.md");
        server.write(&file, &text);
        let agent = server.import(name).await;

        let (status, saved) = server.put(&agent, "Helps more", &agent["role_hash"]).await;

        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["effort"], agent["effort"]);
        assert_eq!(
            server.read(&file),
            text.replace("description: 'Helps'", "description: Helps more")
        );
    }
}

#[tokio::test]
async fn an_unsafe_edit_is_reported_and_not_saved() {
    let server = start().await;
    // The alias depends on the anchor in the description.
    let text = "---\nname: helper\ndescription: &d Helps\nother: *d\n---\nBody\n";
    server.write("helper.md", text);
    let agent = server.import("helper").await;

    let (status, error) = server.put(&agent, "Changed", &agent["role_hash"]).await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert_eq!(error["code"], "invalid_role");
    assert_eq!(server.read("helper.md"), text);
    assert_eq!(server.listed("helper").await["description"], "Helps");
}

#[tokio::test]
async fn edit_after_outside_change_is_held() {
    let server = start().await;
    let agent = server.create("webmaster").await;
    let outside = server.read("webmaster.md") + "Added by hand.\n";
    server.write("webmaster.md", &outside);
    assert_eq!(server.listed("webmaster").await["changed_outside"], true);

    let (status, error) = server.put(&agent, "Mine", &agent["role_hash"]).await;

    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "changed_outside");
    assert!(error["message"].is_string());
    assert_eq!(error["current"], outside);
    assert_eq!(error["hash"], content_hash(&outside));
    assert_eq!(server.read("webmaster.md"), outside);
    assert_eq!(server.file_names(), ["webmaster.md"]);
}

#[tokio::test]
async fn a_held_edit_shows_the_fields_of_the_file() {
    let server = start().await;
    let agent = server.create("webmaster").await;
    let outside = "---\nname: webmaster\ndescription: >\n  Two\n  lines\nmodel: inherit\n\
                   color: green\n---\nBy hand.\n";
    server.write("webmaster.md", outside);

    let (_, held) = server.put(&agent, "Mine", &agent["role_hash"]).await;

    assert_eq!(held["code"], "changed_outside", "{held}");
    assert_eq!(
        held["role"],
        json!({
            "description": "Two lines",
            "model": "inherit",
            "effort": null,
            "body": "By hand.\n",
        })
    );
    assert_eq!(held["reason"], Value::Null);
    // Sent back with the new hash, they accept the file as it is.
    let mut edit = held["role"].clone();
    edit["seen_hash"] = held["hash"].clone();
    let path = format!("/api/agents/{}", agent["id"].as_str().unwrap());
    let (status, saved) = server.send(Method::PUT, &path, Some(edit)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["changed_outside"], false);
    assert_eq!(saved["description"], "Two lines");
    assert_eq!(server.read("webmaster.md"), outside);
}

#[tokio::test]
async fn a_held_edit_says_why_the_file_is_not_this_agent() {
    let server = start().await;
    let agent = server.create("webmaster").await;
    let renamed = server
        .read("webmaster.md")
        .replace("name: webmaster", "name: other");

    for (outside, reason) in [
        ("No header here.\n", "no agent header"),
        (renamed.as_str(), "the name must stay webmaster"),
    ] {
        server.write("webmaster.md", outside);

        let (status, held) = server.put(&agent, "Mine", &agent["role_hash"]).await;

        assert_eq!(status, StatusCode::CONFLICT, "{held}");
        assert_eq!(held["code"], "changed_outside");
        assert_eq!(held["current"], outside);
        assert_eq!(held["hash"], content_hash(outside));
        assert!(held.as_object().unwrap().contains_key("role"), "{held}");
        assert_eq!(held["role"], Value::Null);
        assert!(held["reason"].as_str().unwrap().contains(reason), "{held}");
    }
}

#[tokio::test]
async fn edit_with_the_shown_hash_is_saved() {
    let server = start().await;
    let agent = server.create("webmaster").await;
    let outside = server
        .read("webmaster.md")
        .replace("model: sonnet\n", "model: sonnet\ncolor: green\n");
    server.write("webmaster.md", &outside);
    let (status, error) = server.put(&agent, "Mine", &agent["role_hash"]).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");

    let (status, saved) = server.put(&agent, "Mine", &error["hash"]).await;

    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["changed_outside"], false);
    let text = server.read("webmaster.md");
    assert!(text.contains("color: green\n"), "{text}");
    assert!(text.contains("description: Mine\n"), "{text}");
}

#[tokio::test]
async fn a_second_outside_change_is_held_again() {
    let server = start().await;
    let agent = server.create("webmaster").await;
    let first = server.read("webmaster.md") + "One.\n";
    server.write("webmaster.md", &first);
    let (_, held) = server.put(&agent, "Mine", &agent["role_hash"]).await;
    let second = first + "Two.\n";
    server.write("webmaster.md", &second);

    let (status, error) = server.put(&agent, "Mine", &held["hash"]).await;

    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["current"], second);
    assert_eq!(error["hash"], content_hash(&second));
    assert_eq!(server.read("webmaster.md"), second);
}

#[tokio::test]
async fn a_name_changed_outside_is_not_saved() {
    let server = start().await;
    let agent = server.create("webmaster").await;
    let outside = server
        .read("webmaster.md")
        .replace("name: webmaster", "name: other");
    server.write("webmaster.md", &outside);

    let (status, error) = server
        .put(&agent, "Mine", &json!(content_hash(&outside)))
        .await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert_eq!(server.read("webmaster.md"), outside);
    let id = agent["id"].as_str().unwrap();
    let role = store::role_for_turn(&server.app, id).await;
    assert!(matches!(role, Err(AgentError::Role(_))), "{role:?}");
}

#[tokio::test]
async fn a_missing_file_is_recreated_and_used_from_the_database() {
    let server = start().await;
    let agent = server.create("webmaster").await;
    let id = agent["id"].as_str().unwrap();
    std::fs::remove_dir_all(&server.app.config.agents_dir).unwrap();

    assert_eq!(server.listed("webmaster").await["changed_outside"], false);
    let role = store::role_for_turn(&server.app, id).await.unwrap();
    assert_eq!(role.description, "Looks after the website");
    let (status, saved) = server.put(&agent, "Back", &agent["role_hash"]).await;

    assert_eq!(status, StatusCode::OK, "{saved}");
    let role = RoleFile::parse(&server.read("webmaster.md")).unwrap();
    assert_eq!(role.description, "Back");
    assert_eq!(mode(&server.file("webmaster.md")), 0o600);
}

#[tokio::test]
async fn role_for_turn_reads_the_file() {
    let server = start().await;
    let agent = server.create("webmaster").await;
    server.write("webmaster.md", &(server.read("webmaster.md") + "More.\n"));

    let role = store::role_for_turn(&server.app, agent["id"].as_str().unwrap())
        .await
        .unwrap();

    assert!(role.body.ends_with("More.\n"), "{}", role.body);
}

#[tokio::test]
async fn a_linked_file_stays_a_link() {
    let server = start().await;
    std::fs::create_dir_all(&server.app.config.agents_dir).unwrap();
    let target = server.tmp.path().join("dotfiles.md");
    std::fs::write(&target, HANDWRITTEN).unwrap();
    symlink("../../dotfiles.md", server.file("helper.md")).unwrap();
    let agent = server.import("helper").await;

    let (status, saved) = server.put(&agent, "Linked", &agent["role_hash"]).await;

    assert_eq!(status, StatusCode::OK, "{saved}");
    assert!(server.file("helper.md").is_symlink());
    let text = std::fs::read_to_string(&target).unwrap();
    assert!(text.contains("description: Linked"), "{text}");
    assert_eq!(server.file_names(), ["helper.md"]);
}

#[tokio::test]
async fn import_keeps_the_file_identical() {
    let server = start().await;
    server.write("helper.md", HANDWRITTEN);

    let agent = server.import("helper").await;

    assert_eq!(server.read("helper.md"), HANDWRITTEN);
    assert_eq!(agent["name"], "helper");
    assert_eq!(agent["description"], "Helps");
    assert_eq!(agent["role_hash"], content_hash(HANDWRITTEN));
    let (status, error) = server
        .post("/api/agents/import", json!({ "name": "helper" }))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "name_taken");
}

#[tokio::test]
async fn importable_lists_every_unmanaged_file() {
    let server = start().await;
    assert_eq!(server.get("/api/agents/importable").await.1, json!([]));
    server.create("webmaster").await;
    server.write("helper.md", HANDWRITTEN);
    server.write("other-file.md", HANDWRITTEN);
    server.write("notes.md", "No header here.\n");
    server.write("readme.txt", HANDWRITTEN);
    std::fs::write(server.file("binary.md"), [0xff, 0xfe]).unwrap();
    server.write("huge.md", &"x".repeat(70_000));
    symlink("nowhere", server.file("broken.md")).unwrap();
    std::fs::create_dir(server.file("folder.md")).unwrap();
    server.write("folder.md/inside.md", HANDWRITTEN);

    let (status, list) = server.get("/api/agents/importable").await;

    assert_eq!(status, StatusCode::OK);
    let list = list.as_array().unwrap();
    let files: Vec<&str> = list.iter().map(|f| f["file"].as_str().unwrap()).collect();
    assert_eq!(
        files,
        [
            "binary.md",
            "broken.md",
            "helper.md",
            "huge.md",
            "notes.md",
            "other-file.md"
        ]
    );
    assert_eq!(
        list[2],
        json!({"file": "helper.md", "name": "helper", "description": "Helps", "reason": null})
    );
    assert_eq!(
        list[5]["reason"],
        "The file name and the agent name are different."
    );
    assert_eq!(list[5]["name"], "helper");
    for index in [0, 1, 3, 4] {
        assert!(list[index]["reason"].is_string(), "{}", list[index]);
        assert_eq!(list[index]["name"], Value::Null);
        assert_eq!(list[index]["description"], Value::Null);
    }
    let (status, error) = server
        .post("/api/agents/import", json!({ "name": "other-file" }))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
}

#[tokio::test]
async fn archive_keeps_file_and_history() {
    let server = start().await;
    let agent = server.create("webmaster").await;
    let text = server.read("webmaster.md");

    let (status, archived) = server.action(&agent, "archive").await;

    assert_eq!(status, StatusCode::OK, "{archived}");
    assert_eq!(archived["state"], "archived");
    assert_eq!(server.read("webmaster.md"), text);
    assert_eq!(server.listed("webmaster").await, archived);
    assert_eq!(server.get("/api/agents/importable").await.1, json!([]));
    let (status, error) = server.put(&agent, "No", &agent["role_hash"]).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["code"], "archived");
    assert_eq!(server.read("webmaster.md"), text);
    std::fs::remove_file(server.file("webmaster.md")).unwrap();
    for (path, body) in [
        ("/api/agents", new_agent("webmaster")),
        ("/api/agents/import", json!({ "name": "webmaster" })),
    ] {
        let (status, error) = server.post(path, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert_eq!(error["code"], "name_taken");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("archived agent"),
            "{error}"
        );
    }
    assert!(!server.file("webmaster.md").exists());

    let (status, restored) = server.action(&agent, "restore").await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["state"], "active");
}

#[tokio::test]
async fn agents_dir_is_created_if_missing() {
    let server = start().await;
    assert!(!server.app.config.agents_dir.exists());

    server.create("webmaster").await;

    assert!(server.file("webmaster.md").is_file());
    assert_eq!(mode(&server.app.config.agents_dir), 0o700);
}

#[tokio::test]
async fn an_unwritable_folder_is_an_io_error() {
    let server = start().await;
    std::fs::write(server.tmp.path().join("claude"), "a file in the way").unwrap();

    let (status, error) = server.post("/api/agents", new_agent("webmaster")).await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{error}");
    assert_eq!(error["code"], "io");
}

/// U+FFFE and U+FFFF can be written into the file, but the header cannot be read
/// with them.
#[tokio::test]
async fn an_agent_that_could_not_be_read_again_is_not_written() {
    let server = start().await;
    let good = server.create("webmaster").await;
    let text = server.read("webmaster.md");

    for odd in ["\u{fffe}", "\u{ffff}"] {
        let mut new = new_agent("helper");
        new["description"] = json!(format!("Helps {odd} people"));
        let (status, error) = server.post("/api/agents", new).await;

        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
        assert_eq!(error["code"], "invalid_role");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("unusual characters"), "{message}");

        let description = format!("Helps {odd}");
        let (status, error) = server.put(&good, &description, &good["role_hash"]).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
        assert_eq!(error["code"], "invalid_role");
    }

    assert_eq!(server.file_names(), ["webmaster.md"]);
    assert_eq!(server.read("webmaster.md"), text);
    assert_eq!(server.get("/api/agents").await.1, json!([good]));
    // The name is still free.
    server.create("helper").await;
}

impl Server {
    /// Adds an agent as an earlier version could leave it.
    async fn insert(&self, name: &'static str, role_text: String) {
        let row = "INSERT INTO agents VALUES (?1, ?1, ?2, ?3, 'active', '')";
        let add = move |c: &mut rusqlite::Connection| {
            c.execute(row, (name, &role_text, content_hash(&role_text)))?;
            Ok(())
        };
        self.app.db.call(add).await.unwrap();
    }
}

#[tokio::test]
async fn an_agent_that_cannot_be_read_does_not_hide_the_others() {
    let server = start().await;
    let good = server.create("webmaster").await;
    let odd = "---\nname: odd\ndescription: \"Helps \u{fffe}\"\n---\nYou help.\n";
    server.insert("odd", odd.to_owned()).await;
    // As if a later version of Claude Code had taken the name of an agent.
    let plan = HANDWRITTEN.replace("name: helper", "name: plan");
    server.insert("plan", plan.clone()).await;
    server.write("plan.md", &plan);

    let (status, agents) = server.get("/api/agents").await;

    assert_eq!(status, StatusCode::OK, "{agents}");
    assert_eq!(agents.as_array().unwrap().len(), 3);
    assert_eq!(server.listed("webmaster").await, good);
    assert_eq!(good["problem"], Value::Null);
    for (name, reason) in [("odd", "could not be read"), ("plan", "already uses")] {
        let agent = server.listed(name).await;
        let problem = agent["problem"].as_str().unwrap();
        assert!(problem.contains(reason), "{problem}");
        assert_eq!(agent["description"], "");
        assert_eq!(agent["body"], "");

        let (status, error) = server.put(&agent, "Helps", &agent["role_hash"]).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
        assert_eq!(error["code"], "invalid_role");

        let (status, archived) = server.action(&agent, "archive").await;
        assert_eq!(status, StatusCode::OK, "{archived}");
        assert_eq!(archived["state"], "archived");
        assert_eq!(archived["problem"], problem);
        let (status, restored) = server.action(&agent, "restore").await;
        assert_eq!(status, StatusCode::OK, "{restored}");
    }
    // The good one can still be changed.
    let (status, saved) = server.put(&good, "Helps more", &good["role_hash"]).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
}

#[tokio::test]
async fn an_agent_can_be_read_again_once_its_file_is_correct() {
    let server = start().await;
    let odd = HANDWRITTEN.replace("'Helps'", "\"\u{fffe}\"");
    server.insert("helper", odd).await;
    assert!(server.listed("helper").await["problem"].is_string());

    server.write("helper.md", HANDWRITTEN);

    let agent = server.listed("helper").await;
    assert_eq!(agent["problem"], Value::Null);
    assert_eq!(agent["description"], "Helps");
    assert_eq!(agent["role_hash"], content_hash(HANDWRITTEN));
    assert_eq!(agent["changed_outside"], false);
    // Saving it corrects what the app has stored too.
    let (status, saved) = server.put(&agent, "Helps more", &agent["role_hash"]).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    std::fs::remove_file(server.file("helper.md")).unwrap();
    assert_eq!(server.listed("helper").await["description"], "Helps more");
}
