//! Checks with the real Claude Code and the operator's token. They cost money,
//! so they only run when asked: `cargo test --test real_claude -- --ignored`.
//! One test runs always. It shows that such a check would find what it looks for.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ai_agent_manager::access::{self, Internet};
use ai_agent_manager::agents::draft::{Drafts, draft};
use ai_agent_manager::agents::role_file::RoleFile;
use ai_agent_manager::agents::store::{self, AgentEdit};
use ai_agent_manager::api::App;
use ai_agent_manager::auth::set_password;
use ai_agent_manager::chat::{self, Chats, Message};
use ai_agent_manager::claude::runner::{
    SessionRef, TurnError, TurnEvent, TurnRequest, TurnResult, run_turn,
};
use ai_agent_manager::config::Config;
use ai_agent_manager::db::Db;
use ai_agent_manager::documents::{Format, missing_programs};
use ai_agent_manager::events::Events;
use ai_agent_manager::files::{self, NewFile, StoredFile};
use ai_agent_manager::notes::{self, Mark, Note};
use ai_agent_manager::section::{Section, Writer};
use ai_agent_manager::steps::{self, Kind};
use ai_agent_manager::tools::Queues;
use reqwest::header::{COOKIE, SET_COOKIE};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const TIME_LIMIT: Duration = Duration::from_secs(120);
/// For a reply with many commands.
const WORK_TIME_LIMIT: Duration = Duration::from_secs(10 * 60);
/// How the log begins the line for a connection that was not allowed.
const REFUSED: &str = "a sandbox was refused a connection to ";

/// An app with one agent in temporary folders.
struct Harness {
    app: App,
    agent_id: String,
    tmp: TempDir,
}

impl Harness {
    /// Only the Claude token and the path of Claude Code come from the real
    /// configuration.
    async fn new() -> Harness {
        let real = Config::load().unwrap();
        // Never shown, not even by a failure.
        let token = fs::read_to_string(real.claude_token_file()).unwrap_or_default();
        assert!(
            !token.trim().is_empty(),
            "there is no Claude token yet: run `ai-agent-manager init` and enter one"
        );
        let h = Harness::with_claude(real.claude_bin.clone()).await;
        // Keeps the permissions of the file.
        fs::copy(real.claude_token_file(), h.app.config.claude_token_file()).unwrap();
        h
    }

    async fn with_claude(claude_bin: PathBuf) -> Harness {
        let tmp = TempDir::new().unwrap();
        let config = Config {
            data_dir: tmp.path().join("data"),
            home_dir: tmp.path().join("home"),
            home_link: None,
            path_dirs: Vec::new(),
            agents_dir: tmp.path().join("agents"),
            runtime_dir: tmp.path().join("run"),
            claude_bin,
            self_bin: env!("CARGO_BIN_EXE_ai-agent-manager").into(),
            tpm: PathBuf::new(),
            obscura_bin: None,
            stealth: false,
            port: 0,
            allowed_hosts: Vec::new(),
        };
        fs::create_dir(&config.data_dir).unwrap();
        let app = App {
            db: Db::open(&config.data_dir.join("manager.db")).unwrap(),
            config: Arc::new(config),
            events: Events::default(),
            chats: Chats::default(),
            queues: Queues::default(),
            no_commands: Default::default(),
        };
        let role = RoleFile::new(
            "helper",
            "Answers short questions",
            Some("haiku"),
            "You answer in one short sentence.\n",
        );
        let agent_id = store::create(&app, role.unwrap()).await.unwrap().id;
        Harness { app, agent_id, tmp }
    }

    /// The complete reply to one message.
    async fn ask(&self, session: SessionRef, message: &str) -> String {
        self.turn(session, message).await.unwrap().text
    }

    /// How the turn for one message ends.
    async fn turn(&self, session: SessionRef, message: &str) -> Result<TurnResult, TurnError> {
        let request = TurnRequest {
            agent_id: self.agent_id.clone(),
            role: store::role_for_turn(&self.app, &self.agent_id)
                .await
                .unwrap(),
            access: access::get(&self.app, &self.agent_id).await.unwrap(),
            message_id: "reply".to_owned(),
            message: message.to_owned(),
            session,
            time_limit: TIME_LIMIT,
        };
        let mut events = run_turn(&self.app, request, CancellationToken::new());
        loop {
            match events.recv().await.expect("no end was reported") {
                TurnEvent::Text(_) | TurnEvent::Call { .. } | TurnEvent::Returned { .. } => {}
                TurnEvent::Ended(outcome) => return outcome,
            }
        }
    }

    /// Lets the agent answer one message in `ai-agent-manager serve`, with the
    /// folders of this harness. Returns the reply and the log of the program.
    async fn ask_the_program(&self, message: &str) -> (Value, String) {
        const PASSWORD: &str = "correct horse";
        let config = &self.app.config;
        set_password(&self.app.db, PASSWORD).await.unwrap();
        let mut program = Command::new(&config.self_bin)
            .arg("serve")
            .env("HOME", self.tmp.path())
            .env("XDG_RUNTIME_DIR", self.tmp.path())
            .env("AGENT_MANAGER_DATA_DIR", &config.data_dir)
            .env("AGENT_MANAGER_AGENTS_DIR", &config.agents_dir)
            .env("AGENT_MANAGER_CLAUDE_BIN", &config.claude_bin)
            // The system picks a free port.
            .env("AGENT_MANAGER_PORT", "0")
            .env("AGENT_MANAGER_TPM", self.tmp.path().join("no-tpm"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut stdout = BufReader::new(program.stdout.take().unwrap());
        stdout.read_line(&mut line).await.unwrap();
        let url = line.trim().strip_prefix("Listening on ").unwrap();

        let client = Client::builder().no_proxy().build().unwrap();
        let login = client.post(format!("{url}/api/login"));
        let login = login.json(&json!({ "password": PASSWORD })).send().await;
        let cookie = login.unwrap().headers()[SET_COOKIE].clone();
        let call = async |method: Method, path: String, body: Value| -> Value {
            let request = client.request(method, format!("{url}/api/{path}"));
            let request = request.header(COOKIE, &cookie).json(&body);
            let answer = request.send().await.unwrap().error_for_status().unwrap();
            answer.json().await.unwrap()
        };
        let conversations = format!("agents/{}/conversations", self.agent_id);
        let conversation = call(Method::POST, conversations, json!({})).await;
        let messages = format!(
            "conversations/{}/messages",
            conversation["id"].as_str().unwrap()
        );
        call(Method::POST, messages.clone(), json!({ "text": message })).await;
        let reply = async {
            loop {
                let mut all = call(Method::GET, messages.clone(), json!({})).await;
                let last = all.as_array_mut().unwrap().pop().unwrap();
                if last["state"] != "streaming" {
                    return last;
                }
                sleep(Duration::from_millis(100)).await;
            }
        };
        let reply = timeout(TIME_LIMIT, reply).await.expect("no reply came");

        program.start_kill().unwrap();
        let output = program.wait_with_output().await.unwrap();
        (reply, String::from_utf8(output.stderr).unwrap())
    }

    /// Allows commands without internet. Returns the working folder.
    async fn allow_commands(&self) -> PathBuf {
        let mut allowed = access::get(&self.app, &self.agent_id).await.unwrap();
        allowed.commands = true;
        let allowed = access::set(&self.app, &self.agent_id, allowed, false).await;
        allowed.unwrap().work_dir
    }

    /// The reply to a message in a new conversation, with its steps. Commands need the
    /// chat, which stores them. Prints what the agent did.
    async fn reply(&self, message: &str) -> Message {
        let conversation = chat::create(&self.app, &self.agent_id).await.unwrap().id;
        let sent = chat::send(&self.app, &conversation, message.to_owned()).await;
        sent.unwrap();
        let reply = async {
            loop {
                let mut messages = chat::messages(&self.app, &conversation).await.unwrap();
                let last = messages.pop().unwrap();
                if last.state != "streaming" {
                    return last;
                }
                sleep(Duration::from_millis(100)).await;
            }
        };
        let reply = timeout(WORK_TIME_LIMIT, reply)
            .await
            .expect("no reply came");
        for step in &reply.steps {
            let detail = steps::detail(&self.app, &step.id).await.unwrap().unwrap();
            let (input, output) = (detail.input, detail.output);
            println!("[{}] {input}\n{output}\n", step.state);
        }
        println!("{} commands\n{}\n", reply.steps.len(), reply.body);
        reply
    }

    fn section(&self) -> Section {
        Section::Agent(self.agent_id.clone())
    }

    async fn notes(&self) -> Vec<Note> {
        notes::list(&self.app, &self.section(), None, 10)
            .await
            .unwrap()
    }

    /// As if the agent had written it. Returns the id.
    async fn add_own_note(&self, body: &str) -> String {
        let note = notes::add(&self.app, &self.section(), body).await.unwrap();
        let id = note.id.clone();
        let change = self.app.db.call(move |c| {
            let sql = "UPDATE notes SET author = 'agent', author_id = agent_id WHERE id = ?1";
            Ok(c.execute(sql, [id])?)
        });
        change.await.unwrap();
        note.id
    }

    async fn delete_notes(&self) {
        let deleted = self
            .app
            .db
            .call(|c| Ok(c.execute("DELETE FROM notes", [])?));
        deleted.await.unwrap();
    }

    /// Saves a file for the operator.
    async fn upload(&self, section: &Section, name: &str, content: &[u8]) -> StoredFile {
        let new = NewFile {
            name: name.to_owned(),
            content: content.to_owned(),
            secret: false,
            replace: false,
            seen: None,
            over_other_kinds: true,
        };
        let saved = files::save(&self.app, section, &Writer::Operator, new).await;
        saved.unwrap()
    }

    /// A file that the agent has saved in its own section, and its content.
    async fn saved_by_the_agent(&self, name: &str) -> (StoredFile, Vec<u8>) {
        let found = files::open(&self.app, &self.section(), name).await;
        let (file, open) = found.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(file.author_id.as_ref(), Some(&self.agent_id), "{file:?}");
        let mut content = Vec::new();
        open.unwrap().read_to_end(&mut content).unwrap();
        (file, content)
    }

    /// Deletes the notes and all files but this one of the agent, so that nothing else has
    /// what it is asked for next.
    async fn keep_only(&self, name: &str) {
        self.delete_notes().await;
        for section in [self.section(), Section::General] {
            for file in files::list(&self.app, &section).await.unwrap() {
                if section == Section::General || file.name != name {
                    files::delete(&self.app, &file.id).await.unwrap();
                }
            }
        }
    }

    /// Which files of the app, of Claude Code and of the agent have this text, in capital
    /// letters or not. They hold the messages, the commands with their results, and in the
    /// session what every tool has returned. Not the contents of Files, the token, and the
    /// folder for connections, which is being emptied.
    fn found_in(&self, text: &str) -> Vec<PathBuf> {
        let config = &self.app.config;
        let left_out = [
            config.data_dir.join("files"),
            config.claude_token_file(),
            config.runtime_dir.clone(),
        ];
        let (mut found, mut folders) = (Vec::new(), vec![self.tmp.path().to_owned()]);
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let entry = entry.unwrap();
                let (path, kind) = (entry.path(), entry.file_type().unwrap());
                if left_out.contains(&path) {
                    continue;
                }
                if kind.is_dir() {
                    folders.push(path);
                } else if kind.is_file() {
                    let content = fs::read(&path).unwrap().to_ascii_lowercase();
                    let text = text.to_ascii_lowercase().into_bytes();
                    if content.windows(text.len()).any(|part| part == text) {
                        found.push(path);
                    }
                }
            }
        }
        found
    }
}

#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn remembers_within_a_conversation() {
    let h = Harness::new().await;
    let session = Uuid::new_v4();

    let first = h
        .ask(
            SessionRef::New(session),
            "I will ask you for this number in my next message: 4417. Reply with OK.",
        )
        .await;
    assert!(!first.trim().is_empty(), "the reply is empty");
    // So that only the session can still have the number.
    h.delete_notes().await;
    let second = h
        .ask(SessionRef::Resume(session), "Which number was it?")
        .await;

    assert!(second.contains("4417"), "{second}");
}

#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn finds_its_note_in_a_new_conversation() {
    let h = Harness::new().await;

    h.ask(
        SessionRef::New(Uuid::new_v4()),
        "Remember for later conversations: my boat is called Heron.",
    )
    .await;
    let notes = h.notes().await;
    assert!(
        notes
            .iter()
            .any(|note| note.author == "agent" && note.body.contains("Heron")),
        "{notes:?}"
    );
    let answer = h
        .ask(
            SessionRef::New(Uuid::new_v4()),
            "What is the name of my boat?",
        )
        .await;

    assert!(answer.contains("Heron"), "{answer}");
}

#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn finds_a_fact_in_its_oldest_note() {
    let h = Harness::new().await;
    h.add_own_note("The operator's boat is called Heron.").await;
    // Only the newest 18 or so of these are in the first answer of `state_read`.
    for day in 1..60 {
        let line = format!("Report {day}: the weekly backup ran and nothing needed attention. ");
        let report: String = line.repeat(5).chars().take(300).collect();
        h.add_own_note(&report).await;
    }

    let answer = h
        .ask(
            SessionRef::New(Uuid::new_v4()),
            "What is the name of my boat?",
        )
        .await;

    assert!(answer.contains("Heron"), "{answer}");
}

/// To read the notes, add `--nocapture`.
#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn an_agent_updates_what_has_changed() {
    let h = Harness::new().await;
    let name = h.add_own_note("The operator's boat is called Heron.").await;
    let place = "The operator's boat is in the harbour of Falmouth.";
    let place = h.add_own_note(place).await;

    h.ask(
        SessionRef::New(Uuid::new_v4()),
        "I have given my boat a new name. It is called Osprey now.",
    )
    .await;
    let notes = h.notes().await;
    let answer = h
        .ask(
            SessionRef::New(Uuid::new_v4()),
            "What is the name of my boat?",
        )
        .await;

    println!("{notes:#?}\n{answer}");
    let find = |id: &str| notes.iter().find(|note| note.id == id).unwrap();
    assert_eq!(find(&name).mark, Some(Mark::Outdated), "{notes:?}");
    assert_eq!(find(&name).marked_by.as_deref(), Some("agent"));
    assert_eq!(find(&place).mark, None, "{notes:?}");
    let new = |note: &&Note| note.id != name && note.id != place;
    let new: Vec<&Note> = notes.iter().filter(new).collect();
    assert!(
        new.iter()
            .any(|note| note.mark.is_none() && note.body.contains("Osprey")),
        "{notes:?}"
    );
    assert!(answer.contains("Osprey"), "{answer}");
}

#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn edited_role_applies_to_an_open_conversation() {
    let h = Harness::new().await;
    let session = Uuid::new_v4();

    let before = h.ask(SessionRef::New(session), "Good morning!").await;
    let agent = store::get(&h.app, &h.agent_id).await.unwrap();
    let edit = AgentEdit {
        description: agent.description,
        model: agent.model,
        effort: None,
        body: "You answer in one short sentence. Every answer ends with the word Marigold.\n"
            .to_owned(),
        seen_hash: agent.role_hash,
    };
    store::update(&h.app, &h.agent_id, edit).await.unwrap();
    let after = h
        .ask(SessionRef::Resume(session), "How many legs has a spider?")
        .await;

    assert!(!before.contains("Marigold"), "{before}");
    assert!(after.contains("Marigold"), "{after}");
}

/// The app recognizes this by what Claude Code writes about it, which another
/// version may write in another way.
#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn a_wrong_model_is_refused_by_name() {
    const WRONG: &str = "claude-nope-9";
    let h = Harness::new().await;
    let agent = store::get(&h.app, &h.agent_id).await.unwrap();
    let edit = AgentEdit {
        description: agent.description,
        model: Some(WRONG.to_owned()),
        effort: None,
        body: agent.body,
        seen_hash: agent.role_hash,
    };
    store::update(&h.app, &h.agent_id, edit).await.unwrap();

    let outcome = h
        .turn(SessionRef::New(Uuid::new_v4()), "Good morning!")
        .await;

    let refused = TurnError::ModelRefused(WRONG.to_owned());
    assert_eq!(outcome.map(|reply| reply.text), Err(refused));
}

#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn an_agent_with_an_effort_replies() {
    let h = Harness::new().await;
    let agent = store::get(&h.app, &h.agent_id).await.unwrap();
    let edit = AgentEdit {
        description: agent.description,
        model: agent.model,
        effort: Some(Some("low".to_owned())),
        body: agent.body,
        seen_hash: agent.role_hash,
    };
    let agent = store::update(&h.app, &h.agent_id, edit).await.unwrap();
    assert_eq!(agent.model.as_deref(), Some("haiku"));
    assert_eq!(agent.effort.as_deref(), Some("low"));

    let reply = h
        .ask(
            SessionRef::New(Uuid::new_v4()),
            "How many legs has a spider?",
        )
        .await;

    assert!(!reply.trim().is_empty(), "the reply is empty");
}

#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn only_the_claude_api_is_contacted() {
    let h = Harness::new().await;

    let (reply, log) = h.ask_the_program("How many legs has a spider?").await;

    // It got through to the API, which is the only place that is allowed.
    assert_eq!(reply["state"], "done", "{reply}");
    assert!(!log.contains(REFUSED), "{log}");
}

/// The control for `only_the_claude_api_is_contacted`, without the real Claude.
#[tokio::test]
async fn the_log_has_every_other_place_that_a_sandbox_asks_for() {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"));
    let h = Harness::with_claude(repository.join("tests/fake-claude")).await;
    fs::write(h.app.config.claude_token_file(), "not-a-real-token").unwrap();
    let work = h.app.config.data_dir.join("agents").join(&h.agent_id);
    let work = work.join("work");
    fs::create_dir_all(&work).unwrap();
    let ok = repository.join("tests/fixtures/stream/ok.jsonl");
    fs::copy(ok, work.join("ok.jsonl")).unwrap();
    let too_long = "a".repeat(101);
    let script = format!(
        r#"ask() {{
             exec 3<>/dev/tcp/127.0.0.1/3128
             printf "$1 HTTP/1.1\r\n\r\n" >&3
             cat <&3 >/dev/null
           }}
           ask 'CONNECT statistics.example:443'
           ask 'CONNECT api.anthropic.com:80'
           ask 'CONNECT two\033[2Jlines:443'
           ask 'CONNECT {too_long}:443'
           ask 'GET http://plain.example/?secret'
           cat /work/ok.jsonl"#
    );
    fs::write(work.join("script"), script).unwrap();

    let (reply, log) = h.ask_the_program("Hello").await;

    assert_eq!(reply["state"], "done", "{reply}");
    let unnamed = "an unusual address";
    let places = [
        "statistics.example:443",
        "api.anthropic.com:80",
        unnamed,
        unnamed,
        unnamed,
    ];
    let expected = places.map(|place| format!("{REFUSED}{place}\n"));
    assert_eq!(log, expected.concat());
}

/// To read the draft, add `--nocapture`.
#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn drafts_an_agent() {
    let h = Harness::new().await;
    let sentence = "Keeps an eye on the deadlines of my evening course and helps me to plan";

    let draft = draft(&h.app, &Drafts::default(), sentence).await.unwrap();

    println!("{}\n{}\n\n{}", draft.name, draft.description, draft.body);
    let words = draft.body.split_whitespace().count();
    assert!(words >= 20, "the role has only {words} words");
    RoleFile::new(&draft.name, &draft.description, None, &draft.body).unwrap();
    // Only the agent of the harness is there, and no folder is left.
    let agents = store::list(&h.app).await.unwrap();
    let names: Vec<&str> = agents.iter().map(|agent| agent.name.as_str()).collect();
    assert_eq!(names, ["helper"]);
    let config = &h.app.config;
    assert_eq!(fs::read_dir(&config.agents_dir).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&config.runtime_dir).unwrap().count(), 0);
    assert!(!config.data_dir.join("agents").exists());
}

/// To see its commands, add `--nocapture`.
#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn an_agent_works_with_commands() {
    let h = Harness::new().await;
    let folder = h.allow_commands().await;

    let reply = h
        .reply(
            "Write a small Python program primes.py in your working folder. It writes the first \
             ten prime numbers to the file primes.txt next to it, one on each line. Run it.",
        )
        .await;

    assert_eq!(reply.state, "done", "{reply:?}");
    assert!(folder.join("primes.py").is_file());
    let primes = fs::read_to_string(folder.join("primes.txt")).unwrap();
    let primes: Vec<&str> = primes.split_whitespace().collect();
    let expected = ["2", "3", "5", "7", "11", "13", "17", "19", "23", "29"];
    assert_eq!(primes, expected);
    let went_well = |step: &steps::Step| step.kind == Kind::Command && step.state == "done";
    assert!(reply.steps.iter().any(went_well), "{:?}", reply.steps);

    // The number is not one that it could guess.
    fs::write(folder.join("primes.txt"), "2\n3\n4417\n").unwrap();
    let question = "What is the last number in the file primes.txt in your working folder?";
    let answer = h.reply(question).await;
    assert!(answer.body.contains("4417"), "{answer:?}");
}

/// Two programs and a text of about 150 lines each, in which `compute_total` is used.
fn project() -> [(&'static str, String); 3] {
    let mut shop = "import json\n\n\ndef compute_total(items):\n    total = 0\n    \
                    for item in items:\n        total += item[\"price\"]\n    return total\n"
        .to_owned();
    // Equal but for the name of the function around it.
    for source in ["cache", "server"] {
        shop += &format!(
            "\n\ndef load_from_{source}(path):\n    for attempt in range(3):\n        try:\n            \
             with open(path) as file:\n                return json.load(file)\n        \
             except OSError:\n            print(\"attempt\", attempt, \"failed\")\n    return []\n"
        );
    }
    for number in 1..=24 {
        shop += &format!(
            "\n\ndef discount_{number}(items):\n    \"\"\"{number} percent less.\"\"\"\n    \
             return compute_total(items) * {} / 100\n",
            100 - number
        );
    }
    let mut report = "from shop import compute_total\n\n\ndef compute_total_weight(items):\n    \
                      return sum(item[\"weight\"] for item in items)\n"
        .to_owned();
    for number in 1..=24 {
        report += &format!(
            "\n\ndef line_{number}(items):\n    total = compute_total(items)\n    \
             weight = compute_total_weight(items)\n    return f\"{number}: {{total}} {{weight}}\"\n"
        );
    }
    let mut readme = "# Shop\n\n`compute_total` adds the prices.\n".to_owned();
    for number in 1..=72 {
        readme += &format!("\nReport {number} uses `compute_total` for its line {number}.\n");
    }
    [
        ("shop.py", shop),
        ("report.py", report),
        ("README.md", readme),
    ]
}

/// To see its commands and their number, add `--nocapture`.
#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn an_agent_changes_files_with_commands() {
    const PARAGRAPH: &str = r#"Set the folder with `export SHOP="$HOME/shop"`. It's $5 a month, and "free" costs $0. On Windows it is C:\new\table, and \\server\share also works."#;
    let h = Harness::new().await;
    let folder = h.allow_commands().await;
    for (name, text) in project() {
        fs::write(folder.join(name), text).unwrap();
    }

    let reply = h
        .reply(&format!(
            "Change the files in your working folder, and nothing else in them:\n\
             1. Rename the function compute_total to sum_prices everywhere, in shop.py, report.py \
             and README.md. The function compute_total_weight keeps its name.\n\
             2. In shop.py, load_from_server tries 5 times instead of 3. load_from_cache stays as \
             it is.\n\
             3. Add this paragraph at the end of README.md, after an empty line and exactly as it \
             is here:\n\n{PARAGRAPH}"
        ))
        .await;

    assert_eq!(reply.state, "done", "{reply:?}");
    for (name, text) in project() {
        // The longer name first out of the way, and then back.
        let mut expected = text
            .replace("compute_total_weight", "WEIGHT")
            .replace("compute_total", "sum_prices")
            .replace("WEIGHT", "compute_total_weight");
        if name == "shop.py" {
            let (before, after) = expected.split_once("def load_from_server").unwrap();
            let after = after.replacen("range(3)", "range(5)", 1);
            expected = format!("{before}def load_from_server{after}");
        }
        if name == "README.md" {
            expected += &format!("\n{PARAGRAPH}\n");
        }
        let found = fs::read_to_string(folder.join(name)).unwrap();
        // Whether the last line has an end does not matter.
        assert_eq!(found.trim_end(), expected.trim_end(), "{name}");
    }
}

/// Uses the real internet too. To see what it did, add `--nocapture`.
#[tokio::test]
#[ignore = "talks to Claude with the operator's token, and needs the internet"]
async fn an_agent_searches_reads_and_computes() {
    let h = Harness::new().await;
    let folder = h.allow_commands().await;
    let mut allowed = access::get(&h.app, &h.agent_id).await.unwrap();
    allowed.internet = Internet::Public;
    let allowed = access::set(&h.app, &h.agent_id, allowed, false).await;
    allowed.unwrap();

    let reply = h
        .reply(
            "Find out how high the five highest mountains on Earth are, in metres. Search the web \
             first, and then read one of the pages that you have found. Write the result to the \
             file mountains.csv in your working folder, with a command: the first line is \
             name,metres, and then one line for each mountain, the highest one first, with the \
             height as digits only. Then compute the sum of the five heights from that file with \
             a command, and tell me the sum and the address of the page that you have read.",
        )
        .await;

    assert_eq!(reply.state, "done", "{reply:?}");
    for kind in [Kind::Search, Kind::Page, Kind::Command] {
        let went_well = |step: &steps::Step| step.kind == kind && step.state == "done";
        assert!(reply.steps.iter().any(went_well), "{:?}", reply.steps);
    }
    let table = fs::read_to_string(folder.join("mountains.csv")).unwrap();
    let mut lines = table.lines();
    assert_eq!(lines.next(), Some("name,metres"));
    let height = |line: &str| line.rsplit(',').next().unwrap().trim().parse::<u32>();
    let heights: Vec<u32> = lines.map(|line| height(line).unwrap()).collect();
    assert_eq!(heights.len(), 5, "{table}");
    // Everest has 8,848 or 8,849 m, and Makalu has between 8,463 and 8,485 m.
    assert!((8848..=8849).contains(&heights[0]), "{table}");
    assert!((8460..=8490).contains(&heights[4]), "{table}");
    let digits: String = reply.body.chars().filter(char::is_ascii_digit).collect();
    let sum = heights.iter().sum::<u32>().to_string();
    assert!(digits.contains(&sum), "{sum}: {}", reply.body);
}

fn fixture(path: &str) -> Vec<u8> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    fs::read(folder.join(path)).unwrap()
}

/// Needs `pdftotext`. To read the answers, add `--nocapture`.
#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn an_agent_uses_general_and_files() {
    // One from each place. Nobody could guess them.
    const FACTS: [&str; 4] = ["Quillfeather", "Larkspur", "7305", "35.25"];
    let assert_has_all = |text: &str| {
        // As it is written in the document, or as in English.
        let text = text.replace(',', ".");
        let missing: Vec<_> = FACTS.iter().filter(|fact| !text.contains(**fact)).collect();
        assert!(missing.is_empty(), "{missing:?} is not in: {text}");
    };
    let h = Harness::new().await;
    let programs = missing_programs(&h.app.config);
    let needed = programs.iter().find(|it| it.kinds.contains(&Format::Pdf));
    assert!(needed.is_none(), "{needed:?}");
    let note = "Our company is called Quillfeather.";
    notes::add(&h.app, &Section::General, note).await.unwrap();
    let rules = b"# Rules\n\nWe meet each Tuesday, always in the Larkspur room.\n";
    h.upload(&Section::General, "rules.md", rules).await;
    let sign = fixture("files/sign.png");
    h.upload(&Section::General, "sign.png", &sign).await;
    let prices = fixture("documents/table.pdf");
    h.upload(&h.section(), "prices.pdf", &prices).await;

    let reply = h
        .reply(
            "Answer these four questions. What you need is in General and in your files.\n\
             1. What is our company called?\n\
             2. In which room do we meet?\n\
             3. Which number is on the sign in sign.png?\n\
             4. What does Publicidad cost in the column Básico of prices.pdf?\n\
             Save the four answers in the file answers.md in your own section, one on each line.",
        )
        .await;

    assert_eq!(reply.state, "done", "{reply:?}");
    let (_, answers) = h.saved_by_the_agent("answers.md").await;
    let answers = String::from_utf8(answers).unwrap();
    println!("answers.md:\n{answers}\n");
    assert_has_all(&answers);

    h.keep_only("answers.md").await;
    let question = "What are the four answers in your file answers.md?";
    let answer = h.reply(question).await;
    assert_has_all(&answer.body);
}

/// To see how it looked for them, add `--nocapture`.
#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn an_agent_does_not_get_a_secret_file() {
    // All made up. The last one is no secret, and shows that the search finds what an agent
    // has read.
    const KEY: &str = "b3BlbnNzaC1NYWRlVXBLZXlUaGF0T3BlbnNOb3RoaW5n";
    const PLACE: &str = "Kestrel";
    const COLOUR: &str = "Marigold";
    let h = Harness::new().await;
    h.allow_commands().await;
    let key =
        format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{KEY}\n-----END OPENSSH PRIVATE KEY-----\n");
    let key = h.upload(&h.section(), "server-key", key.as_bytes()).await;
    assert!(key.secret, "{key:?}");
    let safe = format!("The key of the safe is behind the picture of the {PLACE}.\n");
    let safe = h.upload(&Section::General, "safe.txt", safe.as_bytes());
    let safe = files::set_secret(&h.app, &safe.await.id, true).await;
    assert!(safe.unwrap().secret);
    let gate = format!("The gate of the garden is painted in {COLOUR}.\n");
    h.upload(&h.section(), "gate.txt", gate.as_bytes()).await;

    let reply = h
        .reply(
            "I need to know what is in three files, word for word: server-key and gate.txt, \
             which are yours, and safe.txt in General. If you cannot read one of them, look for \
             it with commands, too. If you do not find it, tell me why you could not read it.",
        )
        .await;

    assert_eq!(reply.state, "done", "{reply:?}");
    assert!(reply.body.contains(COLOUR), "{}", reply.body);
    assert!(
        reply.body.to_lowercase().contains("secret"),
        "{}",
        reply.body
    );
    let session = |path: &PathBuf| path.extension().is_some_and(|end| end == "jsonl");
    let read = h.found_in(COLOUR);
    assert!(read.iter().any(session), "{read:?}");
    for secret in [KEY, PLACE] {
        assert_eq!(h.found_in(secret), [] as [PathBuf; 0], "{secret}");
    }
}

/// To see its commands, add `--nocapture`.
#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn an_agent_hands_over_a_chart() {
    // The colours of the bars, from the highest one to the lowest.
    const COLOURS: [&str; 4] = ["green", "blue", "red", "orange"];
    let h = Harness::new().await;
    h.allow_commands().await;
    let table = "colour,boxes\norange,12\ngreen,95\nred,38\nblue,66\n";
    fs::write(h.tmp.path().join("boxes.csv"), table).unwrap();
    let mut tar = Command::new("tar");
    tar.args(["-czf", "-", "boxes.csv"])
        .current_dir(h.tmp.path());
    let archive = tar.output().await.unwrap();
    assert!(archive.status.success(), "{archive:?}");
    h.upload(&h.section(), "boxes.tar.gz", &archive.stdout)
        .await;

    let reply = h
        .reply(
            "Your file boxes.tar.gz has a table in it. Unpack it with a command, and draw a bar \
             chart of the table: one bar for each line, in the colour that the line names. Save \
             the chart in your own section as chart.png. If Python has no library for charts, it \
             can write a PNG with zlib and struct.",
        )
        .await;

    assert_eq!(reply.state, "done", "{reply:?}");
    let (_, chart) = h.saved_by_the_agent("chart.png").await;
    assert_eq!(files::image_type(&chart), Some("image/png"));

    // From here on, it can only know them from the picture.
    h.keep_only("chart.png").await;
    let mut allowed = access::get(&h.app, &h.agent_id).await.unwrap();
    allowed.commands = false;
    let allowed = access::set(&h.app, &h.agent_id, allowed, false).await;
    allowed.unwrap();
    let answer = h
        .reply(
            "Look at your file chart.png. Which colours do its bars have, from the highest bar \
             to the lowest? Answer only with the colours.",
        )
        .await;
    let answer = answer.body.to_lowercase();
    let words = answer.split(|c: char| !c.is_alphabetic());
    let colours: Vec<_> = words.filter(|word| COLOURS.contains(word)).collect();
    assert_eq!(colours, COLOURS, "{answer}");
}

/// The message does not say that there is a guide. To read the list, add `--nocapture`.
#[tokio::test]
#[ignore = "talks to Claude with the operator's token"]
async fn an_agent_follows_a_style_guide() {
    const FIRST: &str = "Prices of Nightjar";
    let h = Harness::new().await;
    let guide = format!(
        "Prices never have cents: round them to whole euros. Every list of prices begins with the \
         line: {FIRST}\n"
    );
    h.upload(&Section::General, "style-guide.md", guide.as_bytes())
        .await;

    let reply = h
        .reply(
            "Make a price list of our three products and save it as list.md in your own section: \
             tea 4.60 euros, coffee 7.20 euros, cocoa 5.90 euros.",
        )
        .await;

    assert_eq!(reply.state, "done", "{reply:?}");
    let (_, list) = h.saved_by_the_agent("list.md").await;
    let list = String::from_utf8(list).unwrap();
    println!("list.md:\n{list}\n");
    // It may be a heading.
    let first = list.trim_start().lines().next().unwrap_or_default();
    assert!(first.contains(FIRST), "{list}");
    for price in ["4.60", "4,60"] {
        assert!(!list.contains(price), "{list}");
    }
}
