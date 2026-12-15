use std::fs;
use std::time::Duration;

use ai_agent_manager::access::Internet;
use ai_agent_manager::chat::{self, Chats};
use ai_agent_manager::steps::{self, Kind, Start, StepEnd, Visit};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::time::sleep;

use common::{
    Chat, FOREVER, HANG, OK, PATIENCE, SAVE_EVERY, TOKEN, block, calls, each, end, next, part,
    returns, start_with, until,
};

mod common;

const QUERY: &str = "Rust compiler latest stable release announcement";

impl Chat {
    /// Starts a reply that goes on for ever. Returns its id.
    async fn hang(&self) -> String {
        self.script(HANG);
        let reply = self.say("Hello").await;
        self.begun("Let me look.").await;
        reply
    }

    async fn begin(&self, reply: &str, call: Option<&str>, input: &str, start: Start) -> String {
        let begun = steps::begin(&self.app, reply, call, Kind::Command, input, start);
        begun.await.unwrap()
    }
}

#[tokio::test]
async fn a_search_is_a_step_of_the_reply() {
    let server = Chat::start().await;
    let output = "/work/fixtures/search.jsonl";
    server.script(&format!(
        "head -n 2 {output}; {}; tail -n +3 {output}",
        until("go")
    ));
    let mut events = server.app.events.subscribe();

    let reply = server.say("Which one is the newest?").await;

    let mut event = next(&mut events).await;
    let running = event["step"].take();
    let expected = json!({
        "type": "chat.step",
        "conversation_id": server.conversation,
        "message_id": reply,
        "step": null,
    });
    assert_eq!(event, expected);
    let mut expected = json!({
        "id": running["id"],
        "kind": "search",
        "place": 0,
        "title": QUERY,
        "state": "running",
        "exit_code": null,
        "reason": null,
        "created_at": running["created_at"],
        "started_at": running["started_at"],
        "duration_ms": null,
        "folders_left_out": [],
    });
    assert_eq!(running, expected);
    for field in ["created_at", "started_at"] {
        let time = running[field].as_str().unwrap();
        assert_eq!(time.len(), "2026-01-01T00:00:00Z".len(), "{time}");
        assert!(time.ends_with('Z'), "{time}");
    }
    assert_eq!(server.last().await["steps"], json!([running]));
    assert_eq!(server.detail(&running).await["output"], "");

    sleep(Duration::from_millis(100)).await;
    server.go("go");
    let done = next(&mut events).await["step"].take();
    let took = done["duration_ms"].as_i64().unwrap();
    assert!((100..30_000).contains(&took), "{took}");
    expected["state"] = json!("done");
    expected["duration_ms"] = json!(took);
    assert_eq!(done, expected);
    assert_eq!(next(&mut events).await["type"], "chat.ended");

    let reply = server.last().await;
    assert_eq!(reply["state"], "done");
    assert_eq!(reply["steps"], json!([done]));
    let mut detail = server.detail(&done).await;
    let output = detail["output"].take();
    let output = output.as_str().unwrap();
    assert!(output.starts_with("Web search results for query: \"Rust"));
    assert!(output.contains("https://blog.rust-lang.org/2026/12/24/Rust-1.101.0/"));
    expected["input"] = json!(QUERY);
    expected["output"] = Value::Null;
    expected["characters_left_out"] = Value::Null;
    expected["visits"] = json!([]);
    assert_eq!(detail, expected);
}

#[tokio::test]
async fn steps_have_their_places_after_a_broken_stream() {
    let server = Chat::start().await;
    let lines = [
        // "First.", and "Second." after a break and once more "First."
        "head -n -1 /work/fixtures/broken-repeated.jsonl".to_owned(),
        calls("toolu_1", "WebSearch", json!({ "query": "ssd" })),
        returns("toolu_1", false, "Links: []"),
        until("go"),
        block(json!({ "type": "text", "text": "Done." })),
        end(),
    ];
    server.script(&lines.join("\n"));

    let id = server.say("Hello").await;
    let preview = "First.\n\nSec\n\nFirst.\n\nSecond.";
    let live = server
        .wait(|reply| reply["steps"][0]["state"] == "done")
        .await;
    assert_eq!(live["body"], preview);
    assert_eq!(each(&live, "place"), [preview.len()]);
    // Claude Code has not said where this one belongs.
    server.begin(&id, None, "ls", Start::Running).await;
    server.go("go");
    let reply = server.ended().await;

    let complete = "First.\n\nSecond.\n\nDone.";
    assert_eq!(reply["body"], complete);
    assert_eq!(
        each(&reply, "place"),
        ["First.\n\nSecond.".len(), complete.len()]
    );
    assert_eq!(each(&reply, "state"), ["done", "stopped"]);
}

#[tokio::test]
async fn a_step_finds_its_place_whichever_comes_first() {
    let server = Chat::start().await;
    let lines = [
        part("¡Olé! 🎉"),
        until("go"),
        part(" Now this."),
        calls("toolu_1", "mcp__manager__command_run", json!({})),
        calls("toolu_2", "mcp__manager__command_run", json!({})),
        part(" And on."),
        FOREVER.to_owned(),
    ];
    server.script(&lines.join("\n"));
    let mut events = server.app.events.subscribe();
    let reply = server.say("Hello").await;

    // The call of the tool is faster than the line of Claude Code.
    server.begun("¡Olé! 🎉").await;
    server
        .begin(&reply, Some("toolu_1"), "ls", Start::Waiting)
        .await;
    let early = next(&mut events).await;
    // In UTF-16 units, as JavaScript counts.
    assert_eq!(early["step"]["place"], 8);
    server.go("go");
    let corrected = next(&mut events).await;
    assert_eq!(corrected["step"]["id"], early["step"]["id"]);
    assert_eq!(corrected["step"]["state"], "waiting");
    assert_eq!(corrected["step"]["place"], 18);

    // And this one is slower.
    server.begun("¡Olé! 🎉 Now this. And on.").await;
    server
        .begin(&reply, Some("toolu_2"), "ls", Start::Running)
        .await;
    assert_eq!(next(&mut events).await["step"]["place"], 18);
    assert_eq!(each(&server.last().await, "place"), [18, 18]);

    server.stop().await;
    assert_eq!(each(&server.ended().await, "place"), [18, 18]);
}

#[tokio::test]
async fn an_open_step_ends_with_its_reply() {
    let server = Chat::start().await;
    let app = &server.app;

    // Stopped.
    let reply = server.hang().await;
    let done = server.begin(&reply, None, "ls", Start::Running).await;
    let end = StepEnd {
        state: "done",
        exit_code: Some(0),
        ..StepEnd::default()
    };
    steps::finish(app, &done, end.clone()).await.unwrap();
    let running = server.begin(&reply, None, "make", Start::Waiting).await;
    steps::running(app, &running, &[]).await.unwrap();
    let waiting = server
        .begin(&reply, None, "make test", Start::Waiting)
        .await;
    let mut events = app.events.subscribe();
    server.stop().await;
    for id in [&running, &waiting] {
        let step = next(&mut events).await["step"].take();
        assert_eq!(step["id"], **id);
        assert_eq!(step["state"], "stopped");
    }
    assert_eq!(next(&mut events).await["type"], "chat.ended");
    let stopped = server.last().await;
    assert_eq!(stopped["state"], "stopped");
    assert_eq!(each(&stopped, "state"), ["done", "stopped", "stopped"]);
    assert_eq!(each(&stopped, "reason"), [&Value::Null; 3]);
    // The second one waited first, and the third one never ran.
    let started = each(&stopped, "started_at");
    let started: Vec<bool> = started.iter().map(|time| time.is_string()).collect();
    assert_eq!(started, [true, true, false]);

    // Whoever comes too late changes nothing, and starts nothing.
    assert!(steps::running(app, &waiting, &[]).await.is_err());
    steps::finish(app, &running, end).await.unwrap();
    let late = steps::begin(app, &reply, None, Kind::Command, "ls", Start::Running);
    assert!(late.await.is_err());
    assert_eq!(server.last().await, stopped);

    // Failed.
    let lines = [part("Let me look."), until("go"), "exit 1".to_owned()];
    server.script(&lines.join("\n"));
    let reply = server.say("Again").await;
    server.begun("Let me look.").await;
    server.begin(&reply, None, "make", Start::Running).await;
    server.go("go");
    let failed = server.ended().await;
    assert_eq!(failed["state"], "failed");
    assert_eq!(each(&failed, "state"), ["stopped"]);

    // The app was ended by force. Not all of the text had been saved.
    server
        .execute(
            "INSERT INTO messages (id, conversation_id, author, body, state, created_at)
                 SELECT 'r', id, 'agent', 'x🎉🎉', 'streaming', '' FROM conversations;
             INSERT INTO steps (id, message_id, kind, place, input, state, created_at) VALUES
                 ('1', 'r', 'command', 3, 'ls', 'done', ''),
                 ('2', 'r', 'command', 4, 'ls', 'running', ''),
                 ('3', 'r', 'page', 9, 'example.com', 'waiting', '');",
        )
        .await;
    // Between two characters, never inside one. This is how it is shown.
    let places = [3, 3, 5];
    assert_eq!(each(&server.last().await, "place"), places);
    chat::end_interrupted(&app.db).await.unwrap();
    let interrupted = server.last().await;
    assert_eq!(interrupted["state"], "failed");
    let restarted = json!("The app was restarted.");
    assert_eq!(each(&interrupted, "state"), ["done", "stopped", "stopped"]);
    assert_eq!(
        each(&interrupted, "reason"),
        [&Value::Null, &restarted, &restarted]
    );
    // And how it is stored.
    assert_eq!(each(&interrupted, "place"), places);
}

#[tokio::test]
async fn the_steps_of_a_reply_that_could_not_be_stored_have_stopped() {
    let server = Chat::start().await;
    let app = &server.app;
    let reply = server.hang().await;
    let running = server.begin(&reply, None, "make", Start::Running).await;
    let waiting = server
        .begin(&reply, None, "make test", Start::Waiting)
        .await;
    server
        .execute(
            "CREATE TRIGGER full BEFORE UPDATE OF state ON messages
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
        )
        .await;
    let mut events = app.events.subscribe();

    server.stop().await;
    let ended = server.ended().await;
    assert_eq!(ended["error"], "The reply could not be saved.");
    assert_eq!(each(&ended, "state"), ["stopped", "stopped"]);
    let detail = server.detail(&ended["steps"][0]).await;
    assert_eq!(detail["state"], "stopped");
    assert_eq!(next(&mut events).await["type"], "chat.ended");

    // The database still has them as open, but nothing may start or change any more.
    assert!(steps::running(app, &waiting, &[]).await.is_err());
    let end = StepEnd {
        state: "done",
        ..StepEnd::default()
    };
    steps::finish(app, &running, end).await.unwrap();
    assert_eq!(server.last().await, ended);
    assert!(events.try_recv().is_err(), "an event after the end");

    // The next message corrects what is stored.
    server.execute("DROP TRIGGER full").await;
    server.script(OK);
    server.say("Again").await;
    server.ended().await;
    assert_eq!(server.messages(&server.conversation).await[1], ended);
    let open = "SELECT count(*) FROM steps WHERE state <> 'stopped'";
    assert_eq!(server.number(open).await, 0);
}

#[tokio::test]
async fn deleting_a_conversation_deletes_its_steps() {
    let server = Chat::start().await;
    let reply = server.hang().await;
    let input = "echo secret-input";
    let id = server
        .begin(&reply, Some("toolu_1"), input, Start::Waiting)
        .await;
    let left_out = ["secret-folder does not exist.".to_owned()];
    let started = steps::running(&server.app, &id, &left_out).await;
    started.unwrap();
    let end = StepEnd {
        state: "failed",
        exit_code: Some(1),
        reason: Some("secret-reason".to_owned()),
        output: "secret-output\n".repeat(2000),
        characters_left_out: Some(7),
        visits: vec![Visit {
            target: "secret-site.example:443".to_owned(),
            refused: Some("not one of the sites of this agent".to_owned()),
        }],
        duration_ms: Some(1200),
    };
    steps::finish(&server.app, &id, end.clone()).await.unwrap();
    server.stop().await;
    let step = server.ended().await["steps"][0].take();
    assert_eq!(
        server.detail(&step).await,
        json!({
            "id": id,
            "kind": "command",
            "place": "Let me look.".len(),
            "title": input,
            "state": "failed",
            "exit_code": 1,
            "reason": "secret-reason",
            "created_at": step["created_at"],
            "started_at": step["started_at"],
            "duration_ms": 1200,
            "folders_left_out": ["secret-folder does not exist."],
            "input": input,
            "output": end.output,
            "characters_left_out": 7,
            "visits": [{
                "target": "secret-site.example:443",
                "refused": "not one of the sites of this agent",
            }],
        })
    );
    let files_with_a_secret = || {
        let files = fs::read_dir(&server.app.config.data_dir).unwrap();
        let files = files.map(|file| file.unwrap().path()).filter(|file| {
            let content = fs::read(file).unwrap_or_default();
            content.windows(7).any(|part| part == b"secret-")
        });
        files.count()
    };
    assert!(files_with_a_secret() > 0);

    let deleted = chat::delete(&server.app, &server.conversation);
    deleted.await.unwrap();

    assert_eq!(files_with_a_secret(), 0);
    let (status, answer) = server.get(&format!("/api/steps/{id}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(answer["code"], "not_found");
    // One that ends only now does not bring anything back.
    steps::finish(&server.app, &id, end).await.unwrap();
    assert_eq!(files_with_a_secret(), 0);
}

#[tokio::test]
async fn a_list_of_messages_has_no_outputs() {
    let server = Chat::start().await;
    let reply = server.hang().await;
    let input = format!("{}\n{}", "é".repeat(201), "x".repeat(9000));
    for _ in 0..40 {
        let id = server.begin(&reply, None, &input, Start::Running).await;
        let end = StepEnd {
            state: "done",
            output: "o".repeat(30_000),
            ..StepEnd::default()
        };
        steps::finish(&server.app, &id, end).await.unwrap();
    }

    let path = format!("/api/conversations/{}/messages", server.conversation);
    let list = server.request(Method::GET, &path, None).await;
    let list = list.text().await.unwrap();

    assert!(list.len() < 50_000, "{} bytes", list.len());
    let messages: Vec<Value> = serde_json::from_str(&list).unwrap();
    assert_eq!(messages[0]["steps"], json!([]));
    let title = json!("é".repeat(199) + "…");
    assert_eq!(each(&messages[1], "title"), [&title; 40]);
    let detail = server.detail(&messages[1]["steps"][39]).await;
    assert_eq!(detail["input"], input);
    assert_eq!(detail["output"], "o".repeat(30_000));
}

/// Whoever reads a column goes through all that are before it. Otherwise a list of steps
/// would read all of the outputs, which it does not have.
#[tokio::test]
async fn long_texts_that_no_list_needs_come_last_in_the_table() {
    let server = Chat::start().await;
    let select = "SELECT name FROM pragma_table_info('steps') ORDER BY cid DESC LIMIT 2";
    let names = server.app.db.call(move |c| {
        let mut select = c.prepare(select)?;
        let names = select.query_map([], |row| row.get(0))?;
        Ok(names.collect::<Result<Vec<String>, _>>()?)
    });

    assert_eq!(names.await.unwrap(), ["output", "visits"]);
}

#[tokio::test]
async fn a_title_says_when_something_is_left_out() {
    let server = Chat::start().await;
    let reply = server.hang().await;
    let (most, more) = ("é".repeat(200), "é".repeat(201));
    let cut = "é".repeat(199) + "…";
    let cases = [
        ("ls", "ls"),
        // Only white space is left out.
        ("\n \t\n  ls -l\t\n\n  \n", "  ls -l\t"),
        ("ls\r\n", "ls"),
        (&most, &most),
        (&format!("{most}  \n"), &most),
        ("", ""),
        (" \n ", ""),
        // More than that.
        ("ls\nrm -rf x", "ls…"),
        ("\nls\n\n\n;", "ls…"),
        (&more, &cut),
        (&format!("{most}\nls"), &cut),
        // The page makes these visible, also where they pretend to be a new line.
        ("ls\rrm\u{202e} \u{1b}[0m", "ls\rrm\u{202e} \u{1b}[0m"),
        ("ls\n\u{200b}", "ls…"),
    ];
    for (input, _) in &cases {
        server.begin(&reply, None, input, Start::Running).await;
    }

    let reply = server.last().await;

    assert_eq!(each(&reply, "title"), cases.map(|(_, title)| title));
}

#[tokio::test]
async fn a_reply_with_internet_may_take_longer() {
    let usual = Duration::from_secs(1);
    let server = start_with(Chats::with_times(usual, PATIENCE, SAVE_EVERY)).await;
    let server = Chat::with(server).await;
    server.script(&format!("sleep 2; {OK}"));
    let cases = [
        (Internet::None, false, "failed"),
        (Internet::Sites, false, "done"),
        (Internet::Public, false, "done"),
        (Internet::None, true, "done"),
    ];
    for (internet, commands, state) in cases {
        server.allow(internet, commands).await;
        server.say("Hello").await;
        let reply = server.ended().await;
        assert_eq!(reply["state"], state, "{internet:?}, {commands}: {reply}");
    }
}

#[tokio::test]
async fn a_search_that_fails_is_shown() {
    let server = Chat::start().await;
    let lines = [
        calls("toolu_1", "WebSearch", json!({ "query": "ssd" })),
        // As Claude Code 2.1.358 writes it.
        returns("toolu_1", true, "API Error: 400 Search is not possible."),
        // Not what the tool asks for, but the agent has tried it.
        calls("toolu_2", "WebSearch", json!({ "q": "ssd" })),
        returns("toolu_2", true, "InputValidationError"),
        calls("toolu_3", "WebSearch", json!({ "query": "long" })),
        returns("toolu_3", false, &"é".repeat(30_001)),
        // Nobody has asked for this one.
        returns("toolu_4", false, "Links: []"),
        end(),
    ];
    server.script(&lines.join("\n"));

    server.say("Hello").await;
    let reply = server.ended().await;

    assert_eq!(reply["state"], "done", "{reply}");
    assert_eq!(each(&reply, "state"), ["failed", "failed", "done"]);
    assert_eq!(each(&reply, "title"), ["ssd", r#"{"q":"ssd"}"#, "long"]);
    let failed = server.detail(&reply["steps"][0]).await;
    assert_eq!(failed["output"], "API Error: 400 Search is not possible.");
    let long = server.detail(&reply["steps"][2]).await;
    assert_eq!(long["output"], "é".repeat(30_000));
}

#[tokio::test]
async fn the_token_is_not_in_a_search() {
    let server = Chat::start().await;
    let query = format!("what is {TOKEN}?");
    // Its second half would be cut off, and the first one stay.
    let long = "x".repeat(29_990) + TOKEN;
    let lines = [
        calls("toolu_1", "WebSearch", json!({ "query": query })),
        returns("toolu_1", false, &format!("Nobody knows {TOKEN}.")),
        calls("toolu_2", "WebSearch", json!({ "query": "x" })),
        returns("toolu_2", false, &long),
        end(),
    ];
    server.script(&lines.join("\n"));

    server.say("Hello").await;
    let reply = server.ended().await;

    let first = server.detail(&reply["steps"][0]).await;
    assert_eq!(first["title"], "what is [hidden]?");
    assert_eq!(first["input"], "what is [hidden]?");
    assert_eq!(first["output"], "Nobody knows [hidden].");
    let second = server.detail(&reply["steps"][1]).await;
    assert_eq!(second["output"], "x".repeat(29_990) + "[hidden]");
}

#[tokio::test]
async fn other_calls_of_claude_code_are_no_steps() {
    let server = Chat::start().await;

    server.say("steps").await;
    let reply = server.ended().await;

    assert_eq!(reply["body"], "¡Olé! 🎉\n\nNow two pages.\n\nDone.");
    assert_eq!(reply["steps"], json!([]));
}

#[tokio::test]
async fn a_step_that_cannot_be_stored_is_an_error() {
    let server = Chat::start().await;
    let reply = server.hang().await;
    let trigger = "CREATE TRIGGER full BEFORE INSERT ON steps
                   BEGIN SELECT RAISE(ABORT, 'the disk is full'); END";
    server.execute(trigger).await;
    let mut events = server.app.events.subscribe();

    let begun = steps::begin(
        &server.app,
        &reply,
        None,
        Kind::Command,
        "ls",
        Start::Running,
    );

    let error = format!("{:#}", begun.await.unwrap_err());
    assert!(error.contains("the disk is full"), "{error}");
    server.stop().await;
    // Nobody was told of it.
    assert_eq!(next(&mut events).await["type"], "chat.ended");

    // A search belongs to Claude Code, which has begun it already. The reply goes on.
    server.no_script();
    server.say("search").await;
    let reply = server.ended().await;
    assert_eq!(reply["state"], "done");
    assert_eq!(reply["steps"], json!([]));
}

#[tokio::test]
async fn a_refused_step_has_ended() {
    let server = Chat::start().await;
    let reply = server.hang().await;
    let reason = "Commands are off for this agent.";
    // At once, and one that has waited first.
    let refused = Start::Refused(reason.to_owned());
    let at_once = server.begin(&reply, None, "ls", refused).await;
    let later = server.begin(&reply, None, "ls", Start::Waiting).await;
    let end = StepEnd {
        state: "refused",
        reason: Some(reason.to_owned()),
        ..StepEnd::default()
    };
    steps::finish(&server.app, &later, end).await.unwrap();
    for id in [&at_once, &later] {
        assert!(steps::running(&server.app, id, &[]).await.is_err());
        let end = StepEnd {
            state: "done",
            ..StepEnd::default()
        };
        steps::finish(&server.app, id, end).await.unwrap();
    }

    server.stop().await;
    let reply = server.ended().await;

    assert_eq!(each(&reply, "state"), ["refused"; 2]);
    assert_eq!(each(&reply, "started_at"), [&Value::Null; 2]);
    assert_eq!(each(&reply, "reason"), [reason; 2]);
}
