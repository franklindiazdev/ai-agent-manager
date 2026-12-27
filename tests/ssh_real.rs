//! Whole logins over SSH: a command in its sandbox, with the real `ssh`, a real `sshd` on this
//! computer and a TPM in software. They need `swtpm` and `sshd`, so they only run when they
//! are asked for:
//!
//! ```sh
//! cargo test --test ssh_real -- --ignored
//! ```
//!
//! An `sshd` without root only lets its own user in. So every login is one of the account that
//! runs these tests. It can only do what the test has chosen, but that runs in the login shell
//! of the account, which reads its own startup files before.

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ai_agent_manager::access::{self, Internet, Site};
use ai_agent_manager::chat::Chats;
use ai_agent_manager::sandbox::{Gate, Reach};
use ai_agent_manager::ssh::{self, shown};
use ai_agent_manager::tools::{Outside, open_channel_with};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use common::ssh::{Sshd, SwTpm};
use common::tools::{Caller, answer, answered, call_to, parts_with};
use common::{Chat, PATIENCE, SAVE_EVERY, start_as, text};

mod common;

/// What a server runs that lets somebody in.
const IN: &str = "echo in";
/// For a server that is not in the list.
const NEW_HOST: &str = "-o StrictHostKeyChecking=accept-new";

/// An agent with a key in its TPM, which may run commands and connect to both servers.
struct World {
    chat: Chat,
    /// The only one that an `sshd` without root lets in.
    user: String,
    /// The line for `authorized_keys`.
    key: String,
    _tpm: SwTpm,
}

/// The servers that there are, in the place of the internet.
#[derive(Clone)]
struct Names(Vec<(&'static str, SocketAddr)>);

impl Names {
    fn new(servers: &[(&'static str, &Sshd)]) -> Names {
        let named = |&(name, server): &(&'static str, &Sshd)| (name, server.address());
        Names(servers.iter().map(named).collect())
    }

    fn gate(&self, reach: Reach, closed_hosts: Vec<String>) -> Gate {
        let Names(names) = self.clone();
        Gate::with_lookup(reach, closed_hosts, move |host, _| {
            let found = names.iter().filter(|(name, _)| *name == host);
            found.map(|&(_, address)| (address, true)).collect()
        })
    }
}

impl World {
    async fn start() -> World {
        let tpm = SwTpm::start();
        let device = tpm.device().to_owned();
        let server = start_as(Chats::with_times(PATIENCE, PATIENCE, SAVE_EVERY), |app| {
            Arc::get_mut(&mut app.config).unwrap().tpm = device;
        });
        let chat = Chat::with(server.await).await;
        let (app, id) = (&chat.app, &chat.agent_id);

        let mut access = access::get(app, id).await.unwrap();
        access.commands = true;
        access.internet = Internet::Sites;
        let sites = ["git.example:22", "other.example:22"];
        access.sites = sites.map(|site| Site::parse(site).unwrap()).into();
        access::set(app, id, access, false).await.unwrap();

        let (status, made) = chat.post(&format!("/api/agents/{id}/ssh/key")).await;
        assert_eq!(status, StatusCode::OK, "{made}");
        let user = Command::new("id").arg("-un").output().unwrap().stdout;
        World {
            key: text(&made["public_key"]),
            user: String::from_utf8(user).unwrap().trim_end().to_owned(),
            chat,
            _tpm: tpm,
        }
    }

    fn login(&self, host: &str) -> String {
        format!("{}@{host}", self.user)
    }

    /// Adds a server to the list, as the operator does. Returns its id.
    async fn list(&self, names: &Names, host: &str) -> String {
        let (app, id) = (&self.chat.app, &self.chat.agent_id);
        let gate = names.gate(Reach::Public, Vec::new());
        let added = ssh::add_server(app, id, &self.login(host), &gate).await;
        added.unwrap();
        let mut stored = ssh::stored(app, id).await.unwrap();
        stored.servers.pop().unwrap().id
    }

    async fn caller(&self, names: &Names) -> Caller {
        let (names, chat) = (names.clone(), &self.chat);
        let outside = Outside {
            new_gate: Box::new(move |reach, closed_hosts| names.gate(reach, closed_hosts)),
            ..Outside::default()
        };
        let context = chat.begin_reply(&chat.agent_id, &chat.conversation).await;
        let reply = context.message_id.clone().unwrap();
        let channel = open_channel_with(&chat.app, context, outside).await;
        Caller::new(reply, channel.unwrap()).await
    }

    /// Something in the working folder of the agent.
    fn folder(&self, name: &str) -> PathBuf {
        let home = &self.chat.app.config.home_dir;
        home.join("Agents/webmaster").join(name)
    }

    /// The exit code of the last command, and what the operator sees of the use of the key.
    async fn last_step(&self) -> (Value, Value) {
        let step = self.chat.steps().await.pop().unwrap();
        let mut step = self.chat.detail(&step).await;
        (step["exit_code"].take(), step["ssh"].take())
    }

    fn not_listed(&self, server: &Sshd) -> String {
        let (kind, fingerprint) = shown(server.host_key().key_data());
        let user = &self.user;
        format!("{user} on a server that is not in the list ({kind} {fingerprint})")
    }
}

/// Whether the last thing that `ssh` says is that this login was refused.
#[track_caller]
fn assert_denied(output: &str, login: &str) {
    let last = output.lines().last();
    let denied = format!("{login}: Permission denied (publickey).");
    assert_eq!(last, Some(&*denied), "{output}");
}

/// The output of a command, and the lines after it.
async fn run(caller: &Caller, command: &str) -> (String, Vec<String>) {
    let call = call_to("command_run", json!({ "command": command }));
    parts(&answer(&caller.send(call).await))
}

fn parts(answer: &str) -> (String, Vec<String>) {
    let (_, output, after) = parts_with("output", answer);
    (output.to_owned(), after.iter().map(|&s| s.into()).collect())
}

/// Whether an `sshd` that says this about its version puts the socket of an agent that is
/// passed on to it in `/tmp`. From 10.1 on, it is below `~/.ssh/agent`. What cannot be read
/// counts as too new.
fn has_sockets_in_tmp(version: &str) -> bool {
    let number = version.split_once("OpenSSH_").and_then(|(_, rest)| {
        let (major, rest) = rest.split_once('.')?;
        let end = rest.find(|c: char| !c.is_ascii_digit());
        let minor = &rest[..end.unwrap_or(rest.len())];
        Some((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?))
    });
    number.is_some_and(|number| number < (10, 1))
}

#[test]
fn only_an_old_sshd_has_its_sockets_in_tmp() {
    for (version, expected) in [
        (
            "OpenSSH_9.6p1 Ubuntu-3ubuntu13.20, OpenSSL 3.0.13 30 Jan 2024\n",
            true,
        ),
        ("OpenSSH_10.0p2, OpenSSL 3.5.1 1 Jul 2025\n", true),
        ("OpenSSH_10.1p1, OpenSSL 3.5.1 1 Jul 2025\n", false),
        ("OpenSSH_11.0, LibreSSL 4.1.0\n", false),
        ("OpenSSH_next\n", false),
        ("", false),
    ] {
        assert_eq!(has_sockets_in_tmp(version), expected, "{version:?}");
    }
}

fn worked(login: &str) -> Value {
    json!({ "login": login, "refused": null })
}

fn refused(reason: &str) -> Value {
    json!({ "login": null, "refused": reason })
}

#[tokio::test]
#[ignore = "needs swtpm and sshd"]
async fn an_agent_logs_in_with_a_key_that_it_cannot_read() {
    let world = World::start().await;
    let git = Sshd::start(&world.key, IN);
    let names = Names::new(&[("git.example", &git)]);
    world.list(&names, "git.example").await;
    let caller = world.caller(&names).await;
    let login = world.login("git.example");

    // Without `-T`, `ssh` remarks on the terminal that it does not get.
    let (output, after) = run(&caller, &format!("ssh -T {login}; find ~ -type f")).await;

    // No question about the host, and no file of a key.
    assert_eq!(output, "in\n");
    assert!(after.is_empty(), "{after:?}");
    assert_eq!(world.last_step().await, (json!(0), json!([worked(&login)])));
}

#[tokio::test]
#[ignore = "needs swtpm and sshd"]
async fn another_server_gets_no_signature() {
    let world = World::start().await;
    let (git, other) = (Sshd::start(&world.key, IN), Sshd::start(&world.key, IN));
    let names = Names::new(&[("git.example", &git), ("other.example", &other)]);
    world.list(&names, "git.example").await;
    let caller = world.caller(&names).await;

    let login = world.login("other.example");
    let (output, after) = run(&caller, &format!("ssh -T {NEW_HOST} {login}")).await;

    assert_denied(&output, &login);
    let reason = world.not_listed(&other);
    assert_eq!(after, [format!("SSH refused: {reason}")]);
    let expected = (json!(255), json!([refused(&reason)]));
    assert_eq!(world.last_step().await, expected);
}

#[tokio::test]
#[ignore = "needs swtpm and sshd"]
async fn a_removed_server_counts_at_once() {
    let world = World::start().await;
    let git = Sshd::start(&world.key, IN);
    let names = Names::new(&[("git.example", &git)]);
    let server_id = world.list(&names, "git.example").await;
    let caller = world.caller(&names).await;
    let login = world.login("git.example");

    let command = format!(
        "ssh -T {login}
         touch first; until [ -e removed ]; do sleep 0.01; done
         ssh -T {login}"
    );
    let call = call_to("command_run", json!({ "command": command }));
    let call = caller.begin(call).await;
    let start = Instant::now();
    while !world.folder("first").exists() {
        assert!(start.elapsed() < PATIENCE, "the first login did not end");
        sleep(Duration::from_millis(5)).await;
    }
    let (app, id) = (&world.chat.app, &world.chat.agent_id);
    ssh::remove_server(app, id, &server_id).await.unwrap();
    fs::write(world.folder("removed"), "").unwrap();
    let (output, _) = parts(&answer(&answered(call).await));

    assert!(output.starts_with("in\n"), "{output}");
    assert_denied(&output, &login);
    let uses = json!([worked(&login), refused(&world.not_listed(&git))]);
    assert_eq!(world.last_step().await, (json!(255), uses));
}

#[tokio::test]
#[ignore = "needs swtpm and sshd"]
async fn a_server_with_new_keys_waits_for_a_look_up() {
    let world = World::start().await;
    let git = Sshd::start(&world.key, IN);
    let names = Names::new(&[("git.example", &git)]);
    let server_id = world.list(&names, "git.example").await;
    let caller = world.caller(&names).await;
    let login = world.login("git.example");
    let command = format!("ssh -T {login}");
    assert_eq!(run(&caller, &command).await.0, "in\n");

    git.new_host_key();
    let (output, _) = run(&caller, &command).await;
    let changed = "REMOTE HOST IDENTIFICATION HAS CHANGED";
    assert!(output.contains(changed), "{output}");
    // `ssh` gives up before it asks for a signature.
    assert_eq!(world.last_step().await, (json!(255), json!([])));

    let (app, id) = (&world.chat.app, &world.chat.agent_id);
    let gate = names.gate(Reach::Public, Vec::new());
    let looked_up = ssh::look_up_again(app, id, &server_id, &gate).await;
    looked_up.unwrap();
    assert_eq!(run(&caller, &command).await.0, "in\n");
    assert_eq!(world.last_step().await, (json!(0), json!([worked(&login)])));
}

#[tokio::test]
#[ignore = "needs swtpm and sshd"]
async fn a_key_in_the_home_still_works() {
    let world = World::start().await;
    let (git, other) = (Sshd::start(&world.key, IN), Sshd::start("", IN));
    let names = Names::new(&[("git.example", &git), ("other.example", &other)]);
    world.list(&names, "git.example").await;
    let caller = world.caller(&names).await;

    let file = "~/.ssh/id_ed25519";
    let make = format!("ssh-keygen -q -t ed25519 -N '' -f {file} && cat {file}.pub");
    let (own_key, _) = run(&caller, &make).await;
    other.authorize(&own_key);
    let login = world.login("other.example");
    let (output, after) = run(&caller, &format!("ssh -T {NEW_HOST} {login}")).await;

    assert!(output.ends_with("\nin\n"), "{output}");
    assert!(after.is_empty(), "{after:?}");
    // The server does not want the key of the TPM, so nobody asks for a signature.
    assert_eq!(world.last_step().await, (json!(0), json!([])));
}

/// The program at the other end can use an agent that was passed on with `ssh -A`. It gets no
/// signature, even for a server from the list.
#[tokio::test]
#[ignore = "needs swtpm and sshd"]
async fn a_passed_on_agent_signs_nothing() {
    // A newer one would write to the real `~/.ssh` of whoever runs this. It takes the home from
    // the account and not from `HOME`, and has no option for another place.
    let version = Command::new("/usr/sbin/sshd").arg("-V").output();
    let version = version.expect("sshd does not start, is it installed?");
    if !has_sockets_in_tmp(&String::from_utf8_lossy(&version.stderr)) {
        eprintln!("skipped, because this sshd may write to ~/.ssh");
        return;
    }

    let world = World::start().await;
    let other = Sshd::start(&world.key, "echo further");
    // This `ssh` runs in the account of the test and not in a sandbox. So it is told to leave
    // the files alone that the account has for SSH.
    let further = format!(
        "ssh -T -F none -o IdentityFile=none -o StrictHostKeyChecking=no \
         -o UserKnownHostsFile=/dev/null -o GlobalKnownHostsFile=/dev/null \
         -p {} {} 2>&1",
        other.address().port(),
        world.login("127.0.0.1")
    );
    let git = Sshd::start(&world.key, &format!("ssh-add -L; {further}"));
    let names = Names::new(&[("git.example", &git), ("other.example", &other)]);
    world.list(&names, "git.example").await;
    world.list(&names, "other.example").await;
    let caller = world.caller(&names).await;
    let [first, second] = ["git.example", "other.example"].map(|host| world.login(host));

    let direct = run(&caller, &format!("ssh -T {second}")).await;
    assert_eq!(direct, ("further\n".to_owned(), Vec::new()));

    let (output, _) = run(&caller, &format!("ssh -T -A {first}")).await;

    // The login worked, and at the other end the key can be seen.
    assert!(output.starts_with(&format!("{}\n", world.key)), "{output}");
    assert_denied(&output, &world.login("127.0.0.1"));
    let reason = "the key cannot be used from another server";
    let expected = json!([worked(&first), refused(reason)]);
    assert_eq!(world.last_step().await, (json!(255), expected));
}
