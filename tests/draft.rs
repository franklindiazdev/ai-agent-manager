use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ai_agent_manager::agents::role_file::RoleFile;
use ai_agent_manager::agents::store;
use ai_agent_manager::api::{App, router};
use ai_agent_manager::auth::set_password;
use ai_agent_manager::chat::Chats;
use ai_agent_manager::claude::runner::{TurnError, run_once};
use ai_agent_manager::config::Config;
use ai_agent_manager::db::Db;
use ai_agent_manager::events::Events;
use ai_agent_manager::tools::Queues;
use reqwest::header::{COOKIE, SET_COOKIE};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;

const PASSWORD: &str = "correct horse";
const TOKEN: &str = "not-a-real-token-5f1c";
const SENTENCE: &str = "Looks after the website of our club";
const UNUSABLE: &str = "Could not draft this agent. Fill in the form instead.";
/// Far more than anything here needs, so that a test fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(30);
/// For a script: says that it runs, and then waits for ever.
const HANG: &str = "touch /work/started; while :; do sleep 1; done";
/// For a script: leaves folders that nobody may look into or change.
const LOCK: &str =
    "mkdir -p locked/inner; touch locked/inner/file; chmod 0 locked/inner; chmod 0 locked";

/// The router on a random port, logged in, with everything in a temporary
/// folder. Its Claude Code is a script that each test writes.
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
    let app = app(tmp.path(), port).await;
    let service = router(app.clone());
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let url = format!("http://127.0.0.1:{port}");
    let client = Client::builder().no_proxy().build().unwrap();
    let cookie = log_in(&client, &url).await;
    let server = Server {
        app,
        url,
        client,
        cookie,
        tmp,
    };
    server.answers(&recorded_draft());
    server
}

async fn app(dir: &Path, port: u16) -> App {
    let data_dir = dir.join("data");
    fs::create_dir(&data_dir).unwrap();
    let db = Db::open(&data_dir.join("manager.db")).unwrap();
    set_password(&db, PASSWORD).await.unwrap();
    let app = App {
        config: Arc::new(Config {
            data_dir,
            home_dir: dir.join("home"),
            home_link: None,
            path_dirs: Vec::new(),
            agents_dir: dir.join("agents"),
            runtime_dir: dir.join("runtime/agent-manager"),
            claude_bin: dir.join("claude"),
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
    fs::write(app.config.claude_token_file(), TOKEN).unwrap();
    app
}

async fn log_in(client: &Client, url: &str) -> String {
    let login = client.post(format!("{url}/api/login"));
    let login = login.json(&json!({ "password": PASSWORD })).send();
    let response = login.await.unwrap();
    let cookie = response.headers()[SET_COOKIE].to_str().unwrap();
    cookie.split(';').next().unwrap().to_owned()
}

fn fixture(name: &str) -> String {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stream");
    fs::read_to_string(fixtures.join(format!("{name}.jsonl"))).unwrap()
}

/// The `result` line of the recording of a draft.
fn recorded_result() -> Value {
    serde_json::from_str(fixture("draft").lines().last().unwrap()).unwrap()
}

/// What Claude answered in that recording.
fn recorded_draft() -> Value {
    recorded_result()["structured_output"].clone()
}

/// For a script: writes this text.
fn prints(text: &str) -> String {
    format!("cat <<'END OF TEXT'\n{}\nEND OF TEXT", text.trim_end())
}

/// The recording of a draft, with another answer of Claude.
fn answering(draft: &Value) -> String {
    let mut result = recorded_result();
    result["structured_output"] = draft.clone();
    let recording = fixture("draft");
    let mut lines: Vec<&str> = recording.lines().collect();
    let result = result.to_string();
    *lines.last_mut().unwrap() = &result;
    prints(&lines.join("\n"))
}

fn write_claude(dir: &Path, script: &str) {
    let path = dir.join("claude");
    fs::write(&path, format!("#!/usr/bin/env bash\n{script}\n")).unwrap();
    fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
}

impl Server {
    /// Makes Claude Code this bash script.
    fn claude(&self, script: &str) {
        write_claude(self.tmp.path(), script);
    }

    /// Makes Claude Code answer with this draft.
    fn answers(&self, draft: &Value) {
        self.claude(&answering(draft));
    }

    async fn send(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let request = self
            .client
            .request(method, format!("{}{path}", self.url))
            .header(COOKIE, &self.cookie)
            .json(&body);
        let response = request.send().await.unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn draft(&self, sentence: &str) -> (StatusCode, Value) {
        let body = json!({ "sentence": sentence });
        self.send(Method::POST, "/api/agents/draft", body).await
    }

    /// The name that a draft with this one gets.
    async fn name_for(&self, name: &str) -> Value {
        let mut draft = recorded_draft();
        draft["name"] = json!(name);
        self.answers(&draft);
        let (status, draft) = self.draft(SENTENCE).await;
        assert_eq!(status, StatusCode::OK, "{draft}");
        draft["name"].clone()
    }

    async fn create(&self, name: &str) -> String {
        let role = RoleFile::new(name, "Looks after the site", None, "You are careful.\n");
        store::create(&self.app, role.unwrap()).await.unwrap().id
    }

    fn agent_file(&self, name: &str, text: &str) {
        fs::create_dir_all(&self.app.config.agents_dir).unwrap();
        fs::write(self.app.config.agents_dir.join(name), text).unwrap();
    }

    /// Everything on disk, but not what is in it.
    fn files(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut folders = vec![self.tmp.path().to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    folders.push(entry.path());
                }
                found.push(entry.path());
            }
        }
        found.sort();
        found
    }
}

/// The folders of the drafts that are being written.
fn folders(app: &App) -> Vec<PathBuf> {
    let entries = fs::read_dir(&app.config.runtime_dir).into_iter().flatten();
    entries.map(|entry| entry.unwrap().path()).collect()
}

async fn wait_until(what: &str, is_so: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < PATIENCE, "it never came to this: {what}");
        sleep(Duration::from_millis(10)).await;
    }
}

/// Waits until this many drafts are running with the script `HANG`.
async fn running(app: &App, number: usize) {
    let started = || {
        let folders = folders(app);
        folders
            .iter()
            .filter(|f| f.join("work/started").exists())
            .count()
    };
    wait_until("drafts are running", || started() == number).await;
}

/// The arguments of every process that has this text in them.
fn processes(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir("/proc").unwrap() {
        // Not a process, or one that has just ended.
        let Ok(arguments) = fs::read(entry.unwrap().path().join("cmdline")) else {
            continue;
        };
        let arguments = String::from_utf8_lossy(&arguments).replace('\0', " ");
        if arguments.contains(text) {
            found.push(arguments);
        }
    }
    found
}

fn assert_failed(answer: &(StatusCode, Value), message: &str) {
    let expected = json!({ "code": "draft_failed", "message": message });
    assert_eq!(*answer, (StatusCode::BAD_GATEWAY, expected));
}

#[tokio::test]
async fn draft_is_returned_and_nothing_is_created() {
    let server = start().await;
    let before = server.files();

    let answer = server.draft(SENTENCE).await;

    let mut expected = recorded_draft();
    let body = expected["body"].as_str().unwrap().trim_end();
    expected["body"] = json!(body);
    assert_eq!(answer, (StatusCode::OK, expected));
    let (_, agents) = server.send(Method::GET, "/api/agents", Value::Null).await;
    assert_eq!(agents, json!([]));
    // Only the folder that holds the folders of drafts.
    let mut after = server.files();
    let runtime = server.tmp.path().join("runtime");
    after.retain(|path| *path != runtime && *path != runtime.join("agent-manager"));
    assert_eq!(after, before);
}

#[tokio::test]
async fn draft_with_a_taken_name_gets_a_suffix() {
    let server = start().await;
    let header = |name: &str| format!("---\nname: {name}\ndescription: Helps\n---\n");

    // An agent.
    server.create("webmaster").await;
    assert_eq!(server.name_for("webmaster").await, "webmaster-2");
    // Also one that is archived, and whose file is gone.
    let id = server.create("webmaster-2").await;
    store::set_archived(&server.app, &id, true).await.unwrap();
    fs::remove_file(server.app.config.agents_dir.join("webmaster-2.md")).unwrap();
    assert_eq!(server.name_for("webmaster").await, "webmaster-3");
    // A file, whatever is in it.
    server.agent_file("webmaster-3.md", "not an agent");
    assert_eq!(server.name_for("webmaster").await, "webmaster-4");
    let link = server.app.config.agents_dir.join("webmaster-4.md");
    symlink("/nowhere", link).unwrap();
    assert_eq!(server.name_for("webmaster").await, "webmaster-5");
    // The header of another file.
    server.agent_file("other.md", &header("webmaster-5"));
    assert_eq!(server.name_for("webmaster").await, "webmaster-6");

    // It is only a proposal, so another draft gets it too.
    assert_eq!(server.name_for("webmaster").await, "webmaster-6");
    assert_eq!(server.name_for("other-name").await, "other-name");
}

#[tokio::test]
async fn a_suffix_stays_within_the_length_of_a_name() {
    let server = start().await;
    let longest = "a".repeat(40);
    server.create(&longest).await;
    assert_eq!(
        server.name_for(&longest).await,
        format!("{}-2", "a".repeat(38))
    );

    let with_hyphen = format!("{}-bc", "a".repeat(37));
    server.create(&with_hyphen).await;
    assert_eq!(
        server.name_for(&with_hyphen).await,
        format!("{}-2", "a".repeat(37))
    );
}

#[tokio::test]
async fn invalid_draft_is_an_error() {
    let server = start().await;
    // As recorded when Claude only wrote text: the result has no such field.
    server.claude(&prints(&fixture("draft-missing")));
    assert_failed(&server.draft(SENTENCE).await, UNUSABLE);

    let changed = |field: &str, value: Value| {
        let mut draft = recorded_draft();
        draft[field] = value;
        draft
    };
    let without = |field: &str| {
        let mut draft = recorded_draft();
        draft.as_object_mut().unwrap().remove(field);
        draft
    };
    let unusable = [
        Value::Null,
        json!({}),
        json!("webmaster"),
        without("name"),
        without("description"),
        without("body"),
        changed("body", json!(["You help."])),
        // `RoleFile::new` refuses these.
        changed("name", json!("!!!")),
        changed("name", json!("x")),
        changed("name", json!("general-purpose")),
        changed("description", json!(" \n")),
        changed("body", json!("x".repeat(64 * 1024))),
    ];
    for draft in unusable {
        server.answers(&draft);
        let answer = server.draft(SENTENCE).await;
        let shown: String = draft.to_string().chars().take(200).collect();
        assert_eq!(answer.1["message"], UNUSABLE, "{shown}");
        assert_failed(&answer, UNUSABLE);
    }
    assert_eq!(folders(&server.app), [] as [PathBuf; 0]);
}

#[tokio::test]
async fn sentence_limits() {
    let server = start().await;
    let longest = "é".repeat(1000);

    for sentence in ["", " \n\t ", &format!("{longest}é")] {
        let (status, error) = server.draft(sentence).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
        assert_eq!(error["code"], "invalid_sentence");
    }
    for body in [json!({}), json!({ "sentence": null })] {
        let path = "/api/agents/draft";
        let (status, error) = server.send(Method::POST, path, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
        assert_eq!(error["code"], "invalid_sentence");
    }
    // White space around it does not count.
    let (status, draft) = server.draft(&format!("\n  {longest}  \n")).await;
    assert_eq!(status, StatusCode::OK, "{draft}");
}

// Decisions that the tests above do not cover.

#[tokio::test]
async fn claude_gets_the_sentence_in_a_private_folder_without_tools() {
    let server = start().await;
    server.claude(&format!(
        "ls -A /work /config /run/manager >/config/before
         printf '%s\\0' \"$@\" >/work/arguments
         cat >/work/stdin
         touch /work/ready
         while [[ ! -e /work/go ]]; do sleep 0.02; done
         {}",
        prints(&fixture("draft"))
    ));

    let look = async {
        wait_until("Claude Code runs", || {
            let folders = folders(&server.app);
            folders
                .iter()
                .any(|folder| folder.join("work/ready").exists())
        })
        .await;
        let found = folders(&server.app);
        let [folder] = &found[..] else {
            panic!("{found:?}");
        };
        for private in ["", "work", "claude", "channel"] {
            let mode = fs::metadata(folder.join(private)).unwrap().permissions();
            assert_eq!(mode.mode() & 0o777, 0o700, "{private}");
        }
        let read = |name: &str| fs::read_to_string(folder.join(name)).unwrap();
        // All of it is new, and there is no socket for tools.
        let before = read("claude/before");
        assert_eq!(
            before,
            "/config:\nbefore\n\n/run/manager:\nproxy.sock\n\n/work:\n"
        );
        // A first line keeps the slash from being a command.
        assert_eq!(
            read("work/stdin"),
            "Message from the operator:\n/clear the desk"
        );
        let arguments = read("work/arguments");
        fs::write(folder.join("work/go"), "").unwrap();
        arguments
    };
    let (answer, arguments) = tokio::join!(server.draft(" /clear the desk\n"), look);

    assert_eq!(answer.0, StatusCode::OK, "{answer:?}");
    let arguments: Vec<&str> = arguments.split_terminator('\0').collect();
    let [
        p,
        prompt,
        instruction,
        tools,
        no_tools,
        json_schema,
        schema,
        rest @ ..,
    ] = &arguments[..]
    else {
        panic!("{arguments:?}");
    };
    assert_eq!(
        [p, prompt, tools, no_tools, json_schema],
        [&"-p", &"--system-prompt", &"--tools", &"", &"--json-schema"]
    );
    let fixed = "--no-session-persistence --restricted --strict-mcp-config \
                 --permission-prompts none --disable-slash-commands \
                 --output-format stream-json --verbose";
    assert_eq!(rest.join(" "), fixed);
    // Everyone on this computer can read the arguments.
    assert!(!instruction.contains("desk") && !schema.contains("desk"));
    let schema: Value = serde_json::from_str(schema).unwrap();
    assert_eq!(
        schema["required"],
        json!(["name", "description", "body"]),
        "{schema}"
    );
    // Claude Code asks again, for money, if a text breaks a limit that it can
    // check. Such a text is repaired instead.
    for field in ["name", "description", "body"] {
        let rules = schema["properties"][field].as_object().unwrap();
        for rule in ["maxLength", "pattern"] {
            assert!(!rules.contains_key(rule), "{field} has {rule}");
        }
    }
}

#[tokio::test]
async fn small_faults_are_repaired() {
    let server = start().await;
    let words = "word ".repeat(60);
    server.answers(&json!({
        "name": " The Web-Master (new)\n",
        "description": format!("\n Looks after\r\n the  site.\u{2028}{words}"),
        "body": "\n\n  You help.\n\nAsk first.\n \n",
    }));

    let (status, draft) = server.draft(SENTENCE).await;

    assert_eq!(status, StatusCode::OK, "{draft}");
    let description = format!("Looks after the site. {}", "word ".repeat(35));
    assert_eq!(
        draft,
        json!({
            "name": "the-web-master-new",
            "description": description.trim_end(),
            "body": "You help.\n\nAsk first.",
        })
    );
    // What the operator gets can be created as it is.
    let created = server.send(Method::POST, "/api/agents", draft).await;
    assert_eq!(created.0, StatusCode::CREATED, "{created:?}");
}

#[tokio::test]
async fn a_turn_that_fails_says_why() {
    let server = start().await;
    let cases = [
        (
            prints(&fixture("api-error")),
            "Invalid API key · Fix external API key",
        ),
        // Claude Code itself gave up on the answers.
        (
            format!("{}; exit 1", prints(&fixture("draft-refused")).trim_end()),
            "Failed to provide valid structured output after 5 attempts — last StructuredOutput \
             error: Output does not match required schema: root: must have required property \
             'description', root: must have required property 'body'",
        ),
        (
            "echo \"Refused $CLAUDE_CODE_OAUTH_TOKEN\" >&2; exit 1".to_owned(),
            "The reply ended unexpectedly: Refused [hidden]",
        ),
    ];
    for (script, reason) in cases {
        server.claude(&script);
        let answer = server.draft(SENTENCE).await;
        assert_failed(&answer, &format!("Could not draft this agent: {reason}"));
        assert_eq!(folders(&server.app), [] as [PathBuf; 0]);
    }

    fs::remove_file(server.app.config.claude_token_file()).unwrap();
    let no_token = "Could not draft this agent: There is no Claude token yet. Run \
                    `ai-agent-manager init` and enter one.";
    assert_failed(&server.draft(SENTENCE).await, no_token);
}

#[tokio::test]
async fn a_draft_has_a_minute() {
    let server = start().await;
    server.claude(HANG);
    // From here on, time jumps to the next moment that something waits for.
    tokio::time::pause();
    let start = Instant::now();

    let answer = server.draft(SENTENCE).await;

    let reason = "The reply took longer than 1 minute and was stopped.";
    assert_failed(&answer, &format!("Could not draft this agent: {reason}"));
    let took = start.elapsed().as_secs();
    assert!((60..63).contains(&took), "{took}");
}

#[tokio::test]
async fn a_failure_of_the_app_itself_is_internal() {
    let server = start().await;
    // Not a folder, so nobody can tell which names are taken.
    fs::write(&server.app.config.agents_dir, "").unwrap();

    let (status, error) = server.draft(SENTENCE).await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(error["code"], "internal");
    let shown = error.to_string();
    assert!(!shown.contains("agents"), "{shown}");
}

#[tokio::test]
async fn giving_up_ends_the_draft() {
    let server = start().await;
    // Goes on writing until the very end, and the app cannot see that end.
    server.claude(
        "touch /work/started
         for i in {1..8}; do
             (n=0; while :; do mkdir -p /config/$i/$((n += 1)); echo >/work/$i-$n; done) \
                 >/dev/null 2>&1 &
         done
         wait",
    );

    let given_up = timeout(Duration::from_millis(700), server.draft(SENTENCE)).await;

    assert!(given_up.is_err(), "it ended by itself: {given_up:?}");
    let start = Instant::now();
    let runtime = server.app.config.runtime_dir.to_str().unwrap().to_owned();
    wait_until("the processes have ended", || {
        processes(&runtime).is_empty()
    })
    .await;
    wait_until("the folder is gone", || folders(&server.app).is_empty()).await;
    assert!(start.elapsed() < Duration::from_secs(3));
    // And nothing comes back.
    sleep(Duration::from_millis(100)).await;
    assert_eq!(folders(&server.app), [] as [PathBuf; 0]);
}

#[tokio::test]
async fn a_locked_folder_does_not_stay() {
    let server = start().await;
    let (lock, answer) = (LOCK, answering(&recorded_draft()));
    server.claude(&format!(
        "for place in /work /config /run/manager; do cd $place; {lock}; done
         chmod 0 /work /config /run/manager
         {answer}"
    ));

    let (status, draft) = server.draft(SENTENCE).await;

    assert_eq!(status, StatusCode::OK, "{draft}");
    assert_eq!(folders(&server.app), [] as [PathBuf; 0]);
}

#[tokio::test]
async fn what_a_link_leads_to_stays_as_it_was() {
    let server = start().await;
    let outside = server.tmp.path().join("outside");
    fs::create_dir_all(outside.join("inner")).unwrap();
    fs::write(outside.join("inner/file"), "Mine.").unwrap();
    let mode = |path: &str, mode: u32| {
        let path = outside.join(path);
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    };
    // Last the folder that hides the others.
    mode("inner/file", 0o440);
    mode("inner", 0o1511);
    mode("", 0o2511);
    // Inside they lead nowhere, but not for the app.
    server.claude(&format!(
        "mkdir locked
         for place in /work /work/locked /config /run/manager; do
             ln -s {0} $place/folder
             ln -s {0}/inner $place/inner
             ln -s {0}/inner/file $place/file
         done
         chmod 0 locked
         {1}",
        outside.display(),
        answering(&recorded_draft())
    ));

    let (status, draft) = server.draft(SENTENCE).await;

    assert_eq!(status, StatusCode::OK, "{draft}");
    assert_eq!(folders(&server.app), [] as [PathBuf; 0]);
    let mode = |path: &str| {
        let metadata = fs::metadata(outside.join(path)).unwrap();
        metadata.permissions().mode() & 0o7777
    };
    let modes = [mode(""), mode("inner"), mode("inner/file")];
    assert_eq!(modes, [0o2511, 0o1511, 0o440]);
    let text = fs::read_to_string(outside.join("inner/file")).unwrap();
    assert_eq!(text, "Mine.");
    // So that the folder of the test can be removed.
    fs::set_permissions(&outside, Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(outside.join("inner"), Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn two_drafts_can_run_at_once() {
    let server = start().await;
    server.claude(HANG);
    let mut first = Box::pin(server.draft(SENTENCE));
    let mut second = Box::pin(server.draft(SENTENCE));
    let third = async {
        running(&server.app, 2).await;
        server.draft(SENTENCE).await
    };

    let (status, error) = tokio::select! {
        answer = &mut first => panic!("{answer:?}"),
        answer = &mut second => panic!("{answer:?}"),
        answer = third => answer,
    };
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(error["code"], "too_many_drafts");
    // A sentence that is refused needs no place.
    let (status, _) = server.draft("").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // The place of one that was given up is free again.
    drop(first);
    running(&server.app, 1).await;
    server.answers(&recorded_draft());
    let (status, draft) = server.draft(SENTENCE).await;
    assert_eq!(status, StatusCode::OK, "{draft}");
}

/// `run_once` without the API around it.
async fn ask(app: &App, instruction: &str, time_limit: Duration) -> Result<Value, TurnError> {
    let schema = json!({ "type": "object" });
    run_once(app, instruction, SENTENCE, schema, time_limit).await
}

#[tokio::test]
async fn run_once_returns_what_claude_answered() {
    let tmp = TempDir::new().unwrap();
    let app = app(tmp.path(), 0).await;
    // The text of Claude is not the answer, not even if it looks like one.
    let without = r#"{"type":"result","is_error":false,"result":"{\"a\":1}"}"#;
    let long = json!({ "text": "x".repeat(1024 * 1024) });
    let cases = [
        (
            answering(&json!({ "a": [1, "é"] })),
            json!({ "a": [1, "é"] }),
        ),
        (answering(&Value::Null), Value::Null),
        (prints(without), Value::Null),
    ];
    for (script, expected) in cases {
        write_claude(tmp.path(), &script);
        assert_eq!(ask(&app, "Draft.", PATIENCE).await, Ok(expected));
    }

    write_claude(tmp.path(), &answering(&long));
    let error = ask(&app, "Draft.", PATIENCE).await.unwrap_err();
    assert!(error.to_string().contains("1 MiB"), "{error}");
    assert_eq!(folders(&app), [] as [PathBuf; 0]);
}

#[tokio::test]
async fn run_once_leaves_nothing_after_its_time_limit() {
    let tmp = TempDir::new().unwrap();
    let app = app(tmp.path(), 0).await;
    write_claude(tmp.path(), HANG);
    // Something to recognise its processes by.
    let instruction = Uuid::new_v4().to_string();

    let look = async {
        running(&app, 1).await;
        processes(&instruction).len()
    };
    let limit = Duration::from_secs(1);
    let (outcome, seen) = tokio::join!(ask(&app, &instruction, limit), look);

    assert!(seen > 0, "no process was seen");
    assert_eq!(outcome, Err(TurnError::TimedOut(limit)));
    assert_eq!(folders(&app), [] as [PathBuf; 0]);
    wait_until("it has ended", || processes(&instruction).is_empty()).await;
}

/// The program itself. It is killed when this is dropped.
struct Program {
    child: Child,
    url: String,
}

impl Drop for Program {
    fn drop(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}

/// Starts the program, which uses the same folders as `app`.
fn serve(dir: &Path) -> Program {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ai-agent-manager"))
        .arg("serve")
        .env("HOME", dir)
        .env("XDG_RUNTIME_DIR", dir.join("runtime"))
        .env("AGENT_MANAGER_DATA_DIR", dir.join("data"))
        .env("AGENT_MANAGER_AGENTS_DIR", dir.join("agents"))
        .env("AGENT_MANAGER_CLAUDE_BIN", dir.join("claude"))
        .env("AGENT_MANAGER_PORT", "0")
        .env("AGENT_MANAGER_TPM", dir.join("no-tpm"))
        .env_remove("AGENT_MANAGER_ALLOWED_HOSTS")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = child.stdout.take().unwrap();
    let mut program = Program {
        child,
        url: String::new(),
    };
    let mut line = String::new();
    BufReader::new(output).read_line(&mut line).unwrap();
    let url = line.trim().strip_prefix("Listening on ");
    program.url = url.expect("it did not start").to_owned();
    program
}

#[tokio::test]
async fn what_a_crash_left_behind_is_removed_at_the_next_start() {
    let tmp = TempDir::new().unwrap();
    let app = app(tmp.path(), 0).await;
    write_claude(tmp.path(), HANG);
    let program = serve(tmp.path());
    let client = Client::builder().no_proxy().build().unwrap();
    let cookie = log_in(&client, &program.url).await;
    let request = client
        .post(format!("{}/api/agents/draft", program.url))
        .header(COOKIE, cookie)
        .json(&json!({ "sentence": SENTENCE }))
        .send();
    let request = tokio::spawn(request);
    running(&app, 1).await;
    let left = folders(&app);
    drop(program);
    assert!(request.await.unwrap().is_err());
    assert_eq!(folders(&app), left);

    // Another copy, which is running, writes a draft at that moment.
    let other = app.clone();
    let other = tokio::spawn(async move { ask(&other, "Draft.", PATIENCE).await });
    running(&app, 2).await;
    let mut in_use = folders(&app);
    in_use.retain(|folder| !left.contains(folder));

    drop(serve(tmp.path()));

    assert_eq!(folders(&app), in_use);
    assert!(!other.is_finished());
    other.abort();
    wait_until("the other draft is gone", || folders(&app).is_empty()).await;
}
