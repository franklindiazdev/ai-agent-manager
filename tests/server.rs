use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ai_agent_manager::agents::role_file::content_hash;
use ai_agent_manager::api::{App, router, router_rechecking_every};
use ai_agent_manager::auth::set_password;
use ai_agent_manager::chat::Chats;
use ai_agent_manager::config::Config;
use ai_agent_manager::db::Db;
use ai_agent_manager::events::{Event, Events};
use ai_agent_manager::tools::Queues;
use reqwest::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN, SET_COOKIE};
use reqwest::{Client, Response, StatusCode};
use tempfile::TempDir;

const PASSWORD: &str = "correct horse";
const POLICY: &str = "default-src 'self'; img-src 'self' data:; \
                      style-src 'self' 'unsafe-inline'; frame-ancestors 'none'";

/// The router on a random port, with its data in a temporary directory.
struct Server {
    app: App,
    url: String,
    client: Client,
    _tmp: TempDir,
}

fn config(dir: PathBuf, port: u16) -> Config {
    Config {
        home_dir: dir.join("home"),
        home_link: None,
        path_dirs: Vec::new(),
        agents_dir: dir.join("agents"),
        claude_bin: dir.join("claude"),
        self_bin: env!("CARGO_BIN_EXE_ai-agent-manager").into(),
        tpm: PathBuf::new(),
        obscura_bin: None,
        stealth: false,
        runtime_dir: dir.join("run"),
        data_dir: dir,
        port,
        allowed_hosts: vec!["agents.example".to_owned()],
    }
}

async fn start() -> Server {
    start_with(router).await
}

/// A server whose event streams look for their login this often.
async fn start_rechecking_every(interval: Duration) -> Server {
    start_with(|app| router_rechecking_every(app, interval)).await
}

async fn start_with(build: impl FnOnce(App) -> axum::Router) -> Server {
    let tmp = TempDir::new().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let db = Db::open(&tmp.path().join("manager.db")).unwrap();
    set_password(&db, PASSWORD).await.unwrap();
    let app = App {
        config: Arc::new(config(tmp.path().to_owned(), port)),
        db,
        events: Events::default(),
        chats: Chats::default(),
        queues: Queues::default(),
        no_commands: Default::default(),
    };
    let service = build(app.clone());
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    Server {
        app,
        url: format!("http://127.0.0.1:{port}"),
        client: Client::builder().no_proxy().build().unwrap(),
        _tmp: tmp,
    }
}

impl Server {
    fn path(&self, path: &str) -> String {
        format!("{}{path}", self.url)
    }

    async fn get(&self, path: &str, cookie: &str) -> Response {
        let request = self.client.get(self.path(path)).header(COOKIE, cookie);
        request.send().await.unwrap()
    }

    async fn post(&self, path: &str, cookie: &str) -> Response {
        let request = self.client.post(self.path(path)).header(COOKIE, cookie);
        request.send().await.unwrap()
    }

    async fn try_login(&self, password: &str) -> Response {
        self.client
            .post(self.path("/api/login"))
            .json(&serde_json::json!({ "password": password }))
            .send()
            .await
            .unwrap()
    }

    /// Logs in and returns the `name=value` pair to send back.
    async fn login(&self) -> String {
        let response = self.try_login(PASSWORD).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        cookie_of(&response)
    }

    async fn text(&self, sql: &'static str) -> String {
        self.app
            .db
            .call(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
            .await
            .unwrap()
    }

    async fn execute(&self, sql: &'static str) {
        self.app
            .db
            .call(move |c| Ok(c.execute_batch(sql)?))
            .await
            .unwrap();
    }
}

fn set_cookie(response: &Response) -> &str {
    response.headers()[SET_COOKIE].to_str().unwrap()
}

fn cookie_of(response: &Response) -> String {
    set_cookie(response).split(';').next().unwrap().to_owned()
}

async fn assert_error(response: Response, status: StatusCode, code: &str) {
    assert_eq!(response.status(), status);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["code"], code, "{body}");
    assert!(body["message"].is_string(), "{body}");
}

#[tokio::test]
async fn api_needs_login() {
    let server = start().await;

    let response = server.get("/api/me", "").await;
    assert_error(response, StatusCode::UNAUTHORIZED, "unauthorized").await;
    let response = server.get("/api/me", "am_session=made-up").await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    // Without a session, nothing under /api says whether it exists.
    for path in ["/api", "/api/", "/api/events", "/api/nothing"] {
        let response = server.get(path, "").await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    // Only the POST of the login route is open.
    let response = server.get("/api/login", "").await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn unknown_api_paths_and_methods_answer_with_json() {
    let server = start().await;
    let cookie = server.login().await;

    for path in ["/api", "/api/", "/api/nothing"] {
        let response = server.get(path, &cookie).await;
        assert_error(response, StatusCode::NOT_FOUND, "not_found").await;
    }
    let response = server.post("/api/me", &cookie).await;
    assert_error(
        response,
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
    )
    .await;
    let response = server
        .client
        .post(server.path("/api/login"))
        .header(CONTENT_TYPE, "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    assert_error(response, StatusCode::BAD_REQUEST, "bad_request").await;
}

#[tokio::test]
async fn wrong_password_is_rejected() {
    let server = start().await;

    let response = server.try_login("wrong horse!").await;

    assert!(!response.headers().contains_key(SET_COOKIE));
    assert_error(response, StatusCode::UNAUTHORIZED, "wrong_password").await;
}

#[tokio::test]
async fn five_failures_cause_a_wait() {
    let server = start().await;
    for _ in 0..5 {
        let response = server.try_login("wrong horse!").await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    let response = server.try_login(PASSWORD).await;

    assert!(!response.headers().contains_key(SET_COOKIE));
    assert_error(response, StatusCode::TOO_MANY_REQUESTS, "too_many_attempts").await;
}

#[tokio::test]
async fn guesses_sent_together_are_counted() {
    let server = start().await;
    let guess = || server.try_login("wrong horse!");

    let responses = tokio::join!(
        guess(),
        guess(),
        guess(),
        guess(),
        guess(),
        guess(),
        guess()
    );

    let statuses = [
        responses.0.status(),
        responses.1.status(),
        responses.2.status(),
        responses.3.status(),
        responses.4.status(),
        responses.5.status(),
        responses.6.status(),
    ];
    let checked = statuses
        .iter()
        .filter(|status| **status == StatusCode::UNAUTHORIZED);
    assert_eq!(checked.count(), 5, "{statuses:?}");
}

#[tokio::test]
async fn login_then_me() {
    let server = start().await;

    let response = server.try_login(PASSWORD).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let header = set_cookie(&response).to_owned();
    assert!(header.starts_with("am_session="), "{header}");
    for attribute in [
        "; HttpOnly",
        "; SameSite=Strict",
        "; Path=/",
        "; Max-Age=2592000",
    ] {
        assert!(header.contains(attribute), "{header}");
    }
    assert!(!header.contains("Secure"), "{header}");

    let response = server.get("/api/me", &cookie_of(&response)).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn the_cookie_is_secure_behind_https() {
    let server = start().await;

    let response = server
        .client
        .post(server.path("/api/login"))
        .header("X-Forwarded-Proto", "https")
        .json(&serde_json::json!({ "password": PASSWORD }))
        .send()
        .await
        .unwrap();

    assert!(set_cookie(&response).contains("; Secure"));
}

#[tokio::test]
async fn logout_ends_the_session() {
    let server = start().await;
    let cookie = server.login().await;
    let other = server.login().await;

    let response = server.post("/api/logout", &cookie).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(set_cookie(&response).contains("; Max-Age=0"));

    let response = server.get("/api/me", &cookie).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = server.get("/api/me", &other).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn an_expired_session_is_refused() {
    let server = start().await;
    let cookie = server.login().await;
    server
        .execute("UPDATE logins SET expires_at = '2000-01-01T00:00:00Z'")
        .await;

    let response = server.get("/api/me", &cookie).await;

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_password_change_ends_sessions() {
    let server = start().await;
    let cookie = server.login().await;

    set_password(&server.app.db, "another password")
        .await
        .unwrap();

    let response = server.get("/api/me", &cookie).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn unknown_host_is_refused() {
    let server = start().await;
    let port = server.app.config.port;

    for path in ["/", "/api/me"] {
        let request = server.client.get(server.path(path));
        let response = request.header(HOST, "evil.example").send().await.unwrap();
        assert_error(response, StatusCode::MISDIRECTED_REQUEST, "unknown_host").await;
    }
    for host in [format!("localhost:{port}"), "agents.example".to_owned()] {
        let request = server.client.get(server.path("/"));
        let response = request.header(HOST, &host).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{host}");
    }
}

#[tokio::test]
async fn cross_origin_post_is_refused() {
    let server = start().await;
    let cookie = server.login().await;
    let logout = |name: &'static str, value: String| {
        let request = server.client.post(server.path("/api/logout"));
        request.header(COOKIE, &cookie).header(name, value).send()
    };
    let port = server.app.config.port;

    for (name, value) in [
        (ORIGIN.as_str(), "https://evil.example".to_owned()),
        (ORIGIN.as_str(), "null".to_owned()),
        (ORIGIN.as_str(), format!("ftp://127.0.0.1:{port}")),
        (ORIGIN.as_str(), "http://127.0.0.1:1".to_owned()),
        ("sec-fetch-site", "cross-site".to_owned()),
        ("sec-fetch-site", "same-site".to_owned()),
    ] {
        let response = logout(name, value.clone()).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{name}: {value}");
    }
    // The login route is checked too.
    let request = server.client.post(server.path("/api/login"));
    let response = request
        .header(ORIGIN, "https://evil.example")
        .json(&serde_json::json!({ "password": PASSWORD }))
        .send()
        .await
        .unwrap();
    assert_error(response, StatusCode::FORBIDDEN, "cross_origin").await;

    for (name, value) in [
        (ORIGIN.as_str(), format!("http://127.0.0.1:{port}")),
        (ORIGIN.as_str(), "https://agents.example".to_owned()),
        ("sec-fetch-site", "same-origin".to_owned()),
        ("sec-fetch-site", "none".to_owned()),
    ] {
        // The first accepted request ends the session, so the rest get 401.
        let response = logout(name, value.clone()).await.unwrap();
        assert_ne!(response.status(), StatusCode::FORBIDDEN, "{name}: {value}");
    }
}

#[tokio::test]
async fn only_the_token_hash_is_stored() {
    let server = start().await;
    let cookie = server.login().await;
    let token = cookie.strip_prefix("am_session=").unwrap();

    let stored = server.text("SELECT token_hash FROM logins").await;

    assert_eq!(token.len(), 64);
    assert_eq!(stored.len(), 64);
    assert_ne!(stored, token);
}

/// So that a page never shows in other colours first. Only a name gets into the page.
#[tokio::test]
async fn the_page_comes_in_the_palette_of_the_browser() {
    let server = start().await;
    let plain = server.get("/", "").await.text().await.unwrap();
    let is_built = !plain.contains("has not been built");
    assert_eq!(plain.contains("<html lang=\"en\">"), is_built, "{plain}");
    let letters = "abcdefghijklmnopqrst";
    for (cookie, palette) in [
        ("am_palette=midnight".to_owned(), Some("midnight")),
        ("am_session=x; am_palette=sand".to_owned(), Some("sand")),
        (format!("am_palette={letters}"), Some(letters)),
        (format!("am_palette={letters}u"), None),
        ("am_palette=".to_owned(), None),
        ("am_palette=Sand".to_owned(), None),
        ("am_palette=sand2".to_owned(), None),
        ("am_palette=a\"><script>".to_owned(), None),
        ("other=midnight".to_owned(), None),
        // Too common a name: another program on this computer may use it.
        ("palette=midnight".to_owned(), None),
        ("xam_palette=midnight".to_owned(), None),
    ] {
        for path in ["/", "/login", "/agents/a1/chat"] {
            let page = server.get(path, &cookie).await.text().await.unwrap();
            let expected = match palette {
                Some(name) => {
                    let chosen = format!("<html data-palette=\"{name}\" lang");
                    plain.replacen("<html lang", &chosen, 1)
                }
                None => plain.clone(),
            };
            assert_eq!(page, expected, "{cookie} at {path}");
        }
    }
    // Nothing else is a page.
    let api = server.get("/api/me", "am_palette=sand").await;
    assert!(!api.text().await.unwrap().contains("sand"));
}

async fn read_until(response: &mut Response, marker: &str) -> String {
    let mut text = String::new();
    while !text.contains(marker) {
        let chunk = tokio::time::timeout(Duration::from_secs(5), response.chunk())
            .await
            .expect("no event in time")
            .unwrap()
            .expect("the stream ended");
        text.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    text
}

#[tokio::test]
async fn events_reach_a_logged_in_client() {
    let server = start().await;
    let cookie = server.login().await;
    let mut response = server.get("/api/events", &cookie).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], "text/event-stream");

    server.app.events.send(Event::AgentChanged {
        agent_id: "a1".to_owned(),
    });

    let text = read_until(&mut response, "a1\"}\n\n").await;
    // First, which web interface this is. The page has the same id, also at the
    // login, so that it can tell when it is an older one. The browser also learns
    // to come back soon after a restart.
    let mut id = String::new();
    for path in ["/", "/index.html", "/login"] {
        let page = server.get(path, "").await.text().await.unwrap();
        let (before, after) = page
            .split_once("<meta name=\"web-version\" content=\"")
            .unwrap();
        let (own, after) = after.split_once("\">").unwrap();
        // It changes with the page.
        assert_eq!(own, content_hash(&format!("{before}{after}")), "{path}");
        id = own.to_owned();
    }
    assert_eq!(
        text,
        format!(
            "retry: 1000\ndata: {{\"type\":\"web.version\",\"id\":\"{id}\"}}\n\n\
             data: {{\"type\":\"agent.changed\",\"agent_id\":\"a1\"}}\n\n"
        )
    );
}

/// Short enough for the tests, long enough to tell two checks apart.
const RECHECK: Duration = Duration::from_millis(100);
/// Never comes during a test, apart from the check made when a stream opens.
const NEVER: Duration = Duration::from_secs(60 * 60);

/// Opens a stream and waits for an event, so that it is known to be running.
async fn open_stream(server: &Server, cookie: &str) -> Response {
    let mut response = server.get("/api/events", cookie).await;
    assert_eq!(response.status(), StatusCode::OK);
    send_note(server);
    read_until(&mut response, "a1\"}\n\n").await;
    response
}

fn send_note(server: &Server) {
    server.app.events.send(Event::NoteChanged {
        agent_id: Some("a1".to_owned()),
    });
}

async fn assert_ends(mut response: Response) {
    let ended = tokio::time::timeout(Duration::from_secs(3), async {
        while response.chunk().await.unwrap().is_some() {}
    });
    ended.await.expect("the stream stayed open");
}

#[tokio::test]
async fn a_stream_ends_at_logout_without_waiting_for_the_next_check() {
    let server = start_rechecking_every(NEVER).await;
    let cookie = server.login().await;
    let stream = open_stream(&server, &cookie).await;

    let response = server.post("/api/logout", &cookie).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    assert_ends(stream).await;
}

#[tokio::test]
async fn a_stream_ends_when_another_process_changes_the_password() {
    let server = start_rechecking_every(RECHECK).await;
    let cookie = server.login().await;
    let stream = open_stream(&server, &cookie).await;

    // `init` runs on its own, with its own connection to the database.
    let db = Db::open(&server.app.config.data_dir.join("manager.db")).unwrap();
    set_password(&db, "another password").await.unwrap();

    assert_ends(stream).await;
}

#[tokio::test]
async fn a_stream_ends_when_its_login_expires_even_if_events_keep_coming() {
    let server = start_rechecking_every(RECHECK).await;
    let cookie = server.login().await;
    let mut stream = open_stream(&server, &cookie).await;
    server
        .execute("UPDATE logins SET expires_at = '2000-01-01T00:00:00Z'")
        .await;

    let ended = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            send_note(&server);
            let next = tokio::time::timeout(RECHECK / 5, stream.chunk()).await;
            if let Ok(chunk) = next {
                if chunk.unwrap().is_none() {
                    break;
                }
                tokio::time::sleep(RECHECK / 5).await;
            }
        }
    });
    ended.await.expect("the stream stayed open");
}

#[tokio::test]
async fn a_stream_with_a_valid_login_stays_open() {
    let server = start_rechecking_every(RECHECK).await;
    let cookie = server.login().await;
    let other = server.login().await;
    let mut stream = open_stream(&server, &cookie).await;

    // Ending another login must not touch this stream.
    server.post("/api/logout", &other).await;
    tokio::time::sleep(RECHECK * 7 / 2).await;
    server.app.events.send(Event::AgentChanged {
        agent_id: "a2".to_owned(),
    });

    let text = read_until(&mut stream, "a2").await;
    assert!(text.contains("agent.changed"), "{text}");
}

#[tokio::test]
async fn a_client_that_falls_behind_is_disconnected() {
    let server = start().await;
    let cookie = server.login().await;
    let mut response = server.get("/api/events", &cookie).await;

    // The test runtime has one thread, so the server cannot read in between.
    for _ in 0..5000 {
        server.app.events.send(Event::NoteChanged {
            agent_id: Some("a1".to_owned()),
        });
    }

    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        while response.chunk().await.unwrap().is_some() {}
    });
    ended.await.expect("the stream stayed open");
}

#[tokio::test]
async fn daily_backup_opens_and_only_seven_are_kept() {
    let server = start().await;
    let dir = server.app.config.data_dir.join("backups");
    std::fs::create_dir(&dir).unwrap();
    for day in 1..=8 {
        std::fs::write(dir.join(format!("manager-2000-01-0{day}.db")), "old").unwrap();
    }
    // Everything else, such as what the operator put there. It neither counts nor
    // goes.
    let mine = [
        // Put there by the app, before a new version changed the database.
        "before-002.db",
        "keep-me.txt",
        "manager-1999-01-01-before-update.db",
        "manager-1999-01-01.db.gz",
        "manager-1999-1-01.db",
        "manager-1999_01_01.db",
        "manager-before-update.db",
        "manager-ééééé.db",
    ];
    for name in mine {
        std::fs::write(dir.join(name), "mine").unwrap();
    }
    // Left by a copy that was interrupted, on whatever day that was.
    std::fs::write(dir.join("manager.partial"), "half").unwrap();

    server.app.db.daily_backup(&dir).await.unwrap();
    // A second run on the same day adds nothing.
    server.app.db.daily_backup(&dir).await.unwrap();

    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    for name in mine {
        assert!(names.iter().any(|left| left == name), "{name} is gone");
    }
    names.retain(|name| !mine.contains(&name.as_str()));
    let today = server.text("SELECT date('now')").await;
    let newest = format!("manager-{today}.db");
    let mut expected: Vec<String> = (3..=8)
        .map(|day| format!("manager-2000-01-0{day}.db"))
        .collect();
    expected.push(newest.clone());
    assert_eq!(names, expected);

    let path = dir.join(newest);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let backup = Db::open(&path).unwrap();
    let hashes: i64 = backup
        .call(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM settings WHERE key = 'password_hash'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(hashes, 1);
}

#[tokio::test]
async fn pages_have_a_content_policy() {
    let server = start().await;
    let built = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("web/dist/index.html")
        .exists();

    for path in ["/", "/agents/a1"] {
        let response = server.get(path, "").await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()["content-security-policy"], POLICY);
        assert_eq!(response.headers()[CONTENT_TYPE], "text/html");
        if !built {
            let body = response.text().await.unwrap();
            assert!(body.contains("The web interface has not been built."));
        }
    }
    let response = server.post("/", "").await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn files_outside_the_web_folder_are_not_served() {
    let server = start().await;
    let port = server.app.config.port;

    // reqwest would normalise the path, so the request is written by hand.
    for path in ["/../../Cargo.toml", "/%2e%2e/%2e%2e/Cargo.toml"] {
        let response = tokio::task::spawn_blocking(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(
                stream,
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            response
        })
        .await
        .unwrap();
        assert!(!response.contains("[package]"), "{path}: {response}");
    }
}

fn serve(tmp: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ai-agent-manager"));
    command
        .arg("serve")
        .env("HOME", tmp.path())
        .env("AGENT_MANAGER_DATA_DIR", tmp.path().join("data"))
        .env("AGENT_MANAGER_AGENTS_DIR", tmp.path().join("agents"))
        // Where it removes what an earlier run left.
        .env("XDG_RUNTIME_DIR", tmp.path())
        // The system picks a free port.
        .env("AGENT_MANAGER_PORT", "0")
        .env("AGENT_MANAGER_TPM", tmp.path().join("no-tpm"))
        .env_remove("AGENT_MANAGER_ALLOWED_HOSTS")
        .stdin(Stdio::null());
    command
}

#[tokio::test]
async fn serve_needs_init() {
    let tmp = TempDir::new().unwrap();
    for with_database in [false, true] {
        if with_database {
            // A database without a password is not initialised either.
            std::fs::create_dir(tmp.path().join("data")).unwrap();
            Db::open(&tmp.path().join("data/manager.db")).unwrap();
        }
        let output = serve(&tmp).output().unwrap();

        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("ai-agent-manager init"), "{stderr}");
        assert_eq!(tmp.path().join("data").exists(), with_database);
    }
}

/// The data folder of a program that is set up, and its database.
async fn set_up(tmp: &TempDir) -> (PathBuf, Db) {
    let data = tmp.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let db = Db::open(&data.join("manager.db")).unwrap();
    set_password(&db, PASSWORD).await.unwrap();
    (data, db)
}

/// `serve` as a process of its own, which is ended with SIGKILL.
struct Program {
    process: std::process::Child,
    url: String,
}

impl Program {
    /// Returns once it listens. `adapt` may change how it is started.
    fn start(tmp: &TempDir, adapt: impl FnOnce(&mut Command)) -> Program {
        let mut command = serve(tmp);
        adapt(&mut command);
        let mut process = command.stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        let mut stdout = BufReader::new(process.stdout.take().unwrap());
        stdout.read_line(&mut line).unwrap();
        let url = line.trim().strip_prefix("Listening on ");
        let url = url.expect("it does not listen").to_owned();
        Program { process, url }
    }

    fn kill(&mut self) {
        self.process.kill().unwrap();
        self.process.wait().unwrap();
    }

    /// Sends a message to a new agent, whose Claude Code runs this script.
    /// Returns the folder that is `/work` for the script.
    async fn reply_with(&self, data: &std::path::Path, script: &str) -> PathBuf {
        let client = Client::builder().no_proxy().build().unwrap();
        let mut cookie = String::new();
        let mut post = async |path: &str, body: serde_json::Value| -> serde_json::Value {
            let request = client.post(format!("{}{path}", self.url));
            let request = request.header(COOKIE, &cookie).json(&body);
            let answer = request.send().await.unwrap().error_for_status().unwrap();
            if answer.headers().contains_key(SET_COOKIE) {
                cookie = cookie_of(&answer);
            }
            answer.json().await.unwrap_or_default()
        };
        post("/api/login", serde_json::json!({ "password": PASSWORD })).await;
        let new = serde_json::json!({ "name": "helper", "description": "Helps", "body": "" });
        let agent = post("/api/agents", new).await["id"].clone();
        let agent = agent.as_str().unwrap();
        let work = data.join("agents").join(agent).join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("script"), script).unwrap();
        let conversations = format!("/api/agents/{agent}/conversations");
        let conversation = post(&conversations, serde_json::json!({})).await["id"].clone();
        let messages = format!(
            "/api/conversations/{}/messages",
            conversation.as_str().unwrap()
        );
        post(&messages, serde_json::json!({ "text": "Hello" })).await;
        work
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[tokio::test]
async fn a_second_copy_with_the_same_data_changes_nothing() {
    let tmp = TempDir::new().unwrap();
    let (data, db) = set_up(&tmp).await;
    let mut first = Program::start(&tmp, |_| ());
    // A reply that the first one is writing.
    let rows = "INSERT INTO agents VALUES ('a', 'helper', '', '', 'active', '');
                INSERT INTO conversations (id, agent_id, created_at) VALUES ('c', 'a', '');
                INSERT INTO messages (id, conversation_id, author, body, state, created_at)
                VALUES ('m', 'c', 'agent', '', 'streaming', '');";
    db.call(move |c| Ok(c.execute_batch(rows)?)).await.unwrap();
    let state = async || -> String {
        let state = "SELECT state FROM messages";
        db.call(|c| Ok(c.query_row(state, [], |row| row.get(0))?))
            .await
            .unwrap()
    };

    // On another port, so that only the folder can tell.
    let mut second = serve(&tmp).stderr(Stdio::piped()).spawn().unwrap();
    // One that is not refused would run on.
    for _ in 0..100 {
        if second.try_wait().unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = second.kill();
    let second = second.wait_with_output().unwrap();

    assert_eq!(second.status.code(), Some(1));
    let error = String::from_utf8_lossy(&second.stderr);
    assert!(error.contains("already running"), "{error}");
    assert!(error.contains(data.to_str().unwrap()), "{error}");
    assert_eq!(state().await, "streaming");

    // A new token can be entered meanwhile.
    let mut init = Command::new(env!("CARGO_BIN_EXE_ai-agent-manager"))
        .arg("init")
        .env("HOME", tmp.path())
        .env("AGENT_MANAGER_DATA_DIR", &data)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = init.stdin.take().unwrap();
    writeln!(stdin, "another password\ntok-123").unwrap();
    drop(stdin);
    assert!(init.wait().unwrap().success());
    assert_eq!(state().await, "streaming");

    // SIGKILL, after which nothing can be cleaned up.
    first.kill();
    Program::start(&tmp, |_| ());
    assert_eq!(state().await, "failed");
}

/// The processes that have this file open.
fn holders(file: &std::path::Path) -> Vec<u32> {
    let mut found = Vec::new();
    for process in std::fs::read_dir("/proc").unwrap() {
        let process = process.unwrap();
        let Ok(id) = process.file_name().to_string_lossy().parse() else {
            continue;
        };
        // One of another user, or one that has just ended.
        let Ok(open) = std::fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        let mut open = open.filter_map(Result::ok);
        if open.any(|open| std::fs::read_link(open.path()).is_ok_and(|open| open == file)) {
            found.push(id);
        }
    }
    found
}

/// Otherwise a sandbox that is a moment late to end would keep the app from
/// starting again.
#[tokio::test]
async fn the_programs_of_a_reply_do_not_hold_the_lock() {
    let tmp = TempDir::new().unwrap();
    let (data, _) = set_up(&tmp).await;
    std::fs::write(data.join("claude-token"), "not-a-real-token").unwrap();
    let mut program = Program::start(&tmp, |command| {
        let fake = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake-claude");
        command.env("AGENT_MANAGER_CLAUDE_BIN", fake);
    });
    let started = program
        .reply_with(&data, "touch /work/started; sleep 60")
        .await;
    for _ in 0..200 {
        if started.join("started").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(started.join("started").exists(), "the reply has not begun");

    let lock = data.canonicalize().unwrap().join("manager.lock");
    assert_eq!(holders(&lock), [program.process.id()]);

    program.kill();
    Program::start(&tmp, |_| ());
}

#[tokio::test]
async fn an_agent_has_the_time_zone_of_the_app() {
    let tmp = TempDir::new().unwrap();
    let (data, _) = set_up(&tmp).await;
    std::fs::write(data.join("claude-token"), "not-a-real-token").unwrap();
    let program = Program::start(&tmp, |command| {
        let fake = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake-claude");
        command.env("AGENT_MANAGER_CLAUDE_BIN", fake);
        command.env("TZ", "Asia/Tokyo");
    });
    // Reads the state as Claude Code would.
    let script = r#"
        date +%z >/work/zone
        say() { printf '{"jsonrpc":"2.0",%s}\n' "$1"; }
        {
            say '"id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}'
            say '"method":"notifications/initialized"'
            say '"id":2,"method":"tools/call","params":{"name":"state_read","arguments":{}}'
            until grep -q '"id":2' /work/answers; do sleep 0.05; done
        } | /opt/ai-agent-manager mcp /run/manager/tools.sock >/work/answers
        touch /work/ready"#;
    let work = program.reply_with(&data, script).await;
    for _ in 0..200 {
        if work.join("ready").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let read = |name| std::fs::read_to_string(work.join(name)).unwrap();
    assert_eq!(read("zone"), "+0900\n");
    let answers = read("answers");
    let answer: serde_json::Value = serde_json::from_str(answers.lines().last().unwrap()).unwrap();
    let state = answer["result"]["content"][0]["text"].as_str().unwrap();
    let state: serde_json::Value = serde_json::from_str(state).unwrap();
    assert_eq!(state["time_zone"], "Asia/Tokyo");
    assert!(
        state["now"].as_str().unwrap().ends_with("+09:00"),
        "{state}"
    );
}

#[tokio::test]
async fn serve_listens_and_makes_a_backup() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let db = Db::open(&data.join("manager.db")).unwrap();
    set_password(&db, PASSWORD).await.unwrap();
    let mut child = serve(&tmp).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();

    let url = line
        .trim()
        .strip_prefix("Listening on ")
        .unwrap_or_default();
    let client = Client::builder().no_proxy().build().unwrap();
    let status = client.get(format!("{url}/api/me")).send().await;
    let mut backups = Vec::new();
    for _ in 0..100 {
        backups = std::fs::read_dir(data.join("backups"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".db"))
            .map(|entry| entry.metadata().unwrap().permissions().mode() & 0o777)
            .collect();
        if !backups.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    child.kill().unwrap();
    child.wait().unwrap();

    assert!(url.starts_with("http://127.0.0.1:"), "{line}");
    assert_eq!(status.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(backups, [0o600]);
}
