//! The routes about commands: what this computer can do, and the home of an agent.
//! `tests/commands.rs` says what these tests need.

use std::collections::BTreeMap;
use std::fs;
use std::future::{Ready, ready};
use std::ops::Deref;
use std::path::Path;
use std::sync::Mutex;

use ai_agent_manager::access::{self, Access, Folder, Internet, Site};
use ai_agent_manager::api::App;
use ai_agent_manager::chat::Chats;
use ai_agent_manager::commands::{NoCommands, browser, check_again};
use ai_agent_manager::documents::missing_programs;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::time::{Instant, pause, resume};

use common::commands::{self, MEGABYTE};
use common::{PATIENCE, SAVE_EVERY, Server, start, start_as};

mod common;

/// The agent of a server.
struct Agent {
    server: Server,
    agent: commands::Agent,
}

impl Deref for Agent {
    type Target = commands::Agent;

    fn deref(&self) -> &commands::Agent {
        &self.agent
    }
}

impl Agent {
    async fn new() -> Agent {
        Agent::with(start().await)
    }

    fn with(server: Server) -> Agent {
        let root = server.app.config.data_dir.parent().unwrap();
        let agent = commands::Agent::of(&root.canonicalize().unwrap(), &server.agent_id);
        Agent { server, agent }
    }

    async fn home_route(&self, method: Method) -> (StatusCode, Value) {
        let path = format!("/api/agents/{}/home", self.id);
        self.server.send(method, &path, None).await
    }

    async fn bytes(&self) -> u64 {
        let (status, answer) = self.home_route(Method::GET).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer["bytes"].as_u64().unwrap()
    }
}

#[tokio::test]
async fn the_home_can_be_emptied() {
    let agent = Agent::new().await;
    // As long as no command has run, there is none.
    assert_eq!(agent.bytes().await, 0);
    assert_eq!(
        agent.home_route(Method::DELETE).await.0,
        StatusCode::NO_CONTENT
    );
    let outside = agent.config.home_dir.join("Outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("file"), "Mine.").unwrap();

    agent.run("true").await;
    assert_eq!(agent.bytes().await, 0);
    let install = format!(
        "mkdir -p ~/a/b; echo mine > file; head -c 1M /dev/urandom > ~/a/b/installed
         ln -s {0} ~/folder; ln -s {0}/file ~/file; ln -s $PWD ~/a/work; chmod 000 ~/a/b",
        outside.display()
    );
    agent.run(&install).await;
    let bytes = agent.bytes().await;
    assert!((MEGABYTE..MEGABYTE + 100_000).contains(&bytes), "{bytes}");

    // While a command uses it.
    let busy = agent.run("touch ready; until [ -e go ]; do sleep 0.01; done; ls -A ~/a");
    let (finished, (status, answer)) = tokio::join!(busy, async {
        agent.wait_for("ready").await;
        let answer = agent.home_route(Method::DELETE).await;
        fs::write(agent.work_dir.join("go"), "").unwrap();
        answer
    });
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(answer["code"], "busy");
    assert_eq!(finished.output, "b\nwork\n");

    // An archived agent has one, too.
    let archive = format!("/api/agents/{}/archive", agent.id);
    assert_eq!(agent.server.post(&archive).await.0, StatusCode::OK);
    assert_eq!(
        agent.home_route(Method::DELETE).await.0,
        StatusCode::NO_CONTENT
    );

    assert_eq!(agent.bytes().await, 0);
    assert!(!agent.home().join("a").exists());
    let kept = |path: &Path| fs::read_to_string(path).unwrap();
    assert_eq!(kept(&agent.work_dir.join("file")), "mine\n");
    assert_eq!(kept(&outside.join("file")), "Mine.");
    // The next command has a home again.
    let finished = agent.run("ls -A ~; touch ~/new").await;
    assert_eq!((&*finished.output, finished.exit_code), ("", Some(0)));

    for method in [Method::GET, Method::DELETE] {
        let path = "/api/agents/none/home";
        let (status, answer) = agent.server.send(method, path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(answer["code"], "not_found");
    }
}

#[tokio::test]
async fn commands_can_only_be_allowed_where_they_work() {
    let access = |agent: &Agent, commands| {
        json!({
            "commands": commands,
            "internet": "none",
            "sites": [],
            "work_dir": agent.work_dir,
            "folders": [],
        })
    };
    let has_browser = browser().is_some();

    let agent = Agent::new().await;
    let (_, system) = agent.server.get("/api/system").await;
    let documents = json!(missing_programs(&agent.server.app.config));
    let expected = json!({ "commands": null, "browser": has_browser, "documents": documents });
    assert_eq!(system, expected);
    let path = format!("/api/agents/{}/access", agent.id);
    let on = access(&agent, true);
    let (status, answer) = agent.server.send(Method::PUT, &path, Some(on)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    let reason = "There is no systemd here.";
    let chats = Chats::with_times(PATIENCE, PATIENCE, SAVE_EVERY);
    let prepare = |app: &mut App| app.no_commands = NoCommands::because(reason);
    let agent = Agent::with(start_as(chats, prepare).await);
    let (_, system) = agent.server.get("/api/system").await;
    let expected = json!({ "commands": reason, "browser": has_browser, "documents": documents });
    assert_eq!(system, expected);
    let path = format!("/api/agents/{}/access", agent.id);
    let (on, off) = (access(&agent, true), access(&agent, false));
    let new = json!({ "name": "other", "description": "", "body": "", "access": on });
    for (method, path, body) in [
        (Method::PUT, &*path, on),
        (Method::POST, "/api/agents", new),
    ] {
        let (status, answer) = agent.server.send(method, path, Some(body)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{answer}");
        assert_eq!(answer, json!({ "code": "no_commands", "message": reason }));
    }
    let (status, answer) = agent.server.send(Method::PUT, &path, Some(off)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

/// A command could not use it now, but the operator must not have to wait to take it away.
#[tokio::test]
async fn something_can_be_taken_away_where_commands_do_not_work() {
    let chats = Chats::with_times(PATIENCE, PATIENCE, SAVE_EVERY);
    let prepare = |app: &mut App| app.no_commands = NoCommands::because("too slow");
    let agent = Agent::with(start_as(chats, prepare).await);
    for folder in ["Notes", "Shop/web", "Other"] {
        fs::create_dir_all(agent.config.home_dir.join(folder)).unwrap();
    }
    let path = format!("/api/agents/{}/access", agent.id);
    let sites = ["example.com", "example.org:8443", "example.net:443"];
    let before = json!({
        "commands": true,
        "internet": "sites",
        "sites": sites,
        "work_dir": agent.work_dir,
        "folders": [
            { "path": "~/Notes", "change": false },
            { "path": "~/Shop", "change": true },
        ],
    });
    // Stored while commands worked.
    let app = &agent.server.app;
    let folder = |name: &str, change| Folder {
        path: agent.config.home_dir.join(name),
        change,
    };
    let stored = Access {
        commands: true,
        internet: Internet::Sites,
        sites: sites.map(|site| Site::parse(site).unwrap()).into(),
        work_dir: agent.work_dir.clone(),
        folders: vec![folder("Notes", false), folder("Shop", true)],
        general: false,
        repos: BTreeMap::new(),
    };
    let save = async |change: Value| {
        let stored = access::set(app, &agent.id, stored.clone(), false);
        stored.await.unwrap();
        let mut new = before.clone();
        for (field, value) in change.as_object().unwrap() {
            new[field] = value.clone();
        }
        agent.server.send(Method::PUT, &path, Some(new)).await
    };
    let folders = |folders: &[(&str, bool)]| {
        let folders = folders.iter();
        let folders = folders.map(|(path, change)| json!({ "path": path, "change": change }));
        json!({ "folders": folders.collect::<Vec<_>>() })
    };

    for less in [
        json!({}),
        json!({ "internet": "none" }),
        json!({ "sites": ["example.org:8443"] }),
        json!({ "sites": ["www.example.com", "example.com:443"] }),
        folders(&[]),
        folders(&[("~/Notes", false), ("~/Shop", false)]),
        folders(&[("~/Shop/web", true)]),
        json!({ "commands": false }),
    ] {
        let (status, answer) = save(less.clone()).await;
        assert_eq!(status, StatusCode::OK, "{less}: {answer}");
    }
    for more in [
        json!({ "internet": "public" }),
        json!({ "sites": ["example.com", "example.edu"] }),
        // Also the port 80.
        json!({ "sites": ["example.net"] }),
        json!({ "sites": ["example.com:22"] }),
        json!({ "sites": ["example.org"] }),
        folders(&[("~/Notes", true)]),
        folders(&[("~/Notes", false), ("~/Other", false)]),
        json!({ "work_dir": "~/Other" }),
    ] {
        let (status, answer) = save(more.clone()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{more}: {answer}");
        assert_eq!(answer["code"], "no_commands", "{answer}");
    }
    // Once they are off, they stay off.
    save(json!({ "commands": false })).await;
    let on = agent.server.send(Method::PUT, &path, Some(before.clone()));
    let (status, answer) = on.await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
}

/// Such as systemd, which can be slow while the computer starts. The clock is moved, so
/// that nobody waits for it.
#[tokio::test]
async fn a_check_that_has_failed_is_repeated_until_commands_work() {
    let chats = Chats::with_times(PATIENCE, PATIENCE, SAVE_EVERY);
    let prepare = |app: &mut App| app.no_commands = NoCommands::because("too slow");
    let agent = Agent::with(start_as(chats, prepare).await);
    let app = &agent.server.app;
    let mut events = app.events.subscribe();
    let checks = Mutex::new(Vec::new());
    pause();
    let start = Instant::now();
    let check = |_| {
        let mut checks = checks.lock().unwrap();
        checks.push(start.elapsed().as_secs());
        ready(match checks.len() {
            1..=2 => Err("too slow".to_owned()),
            3..=6 => Err("no systemd".to_owned()),
            _ => Ok(()),
        })
    };

    check_again(app.clone(), check).await;

    resume();
    let expected = [5, 20, 65, 125, 185, 245, 305];
    assert_eq!(*checks.lock().unwrap(), expected);
    let (_, system) = agent.server.get("/api/system").await;
    assert_eq!(system["commands"], Value::Null);
    let access = json!({
        "commands": true, "internet": "none", "sites": [], "work_dir": agent.work_dir,
        "folders": [],
    });
    let path = format!("/api/agents/{}/access", agent.id);
    // For another reason and for none, but not for each check.
    for _ in 0..2 {
        let event = serde_json::to_value(events.try_recv().unwrap()).unwrap();
        assert_eq!(event, json!({ "type": "system.changed" }));
    }
    assert!(events.try_recv().is_err());
    let (status, answer) = agent.server.send(Method::PUT, &path, Some(access)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    // Where they work, there is nothing to do.
    let never = |_| -> Ready<_> { panic!("it was checked") };
    check_again(app.clone(), never).await;
}
