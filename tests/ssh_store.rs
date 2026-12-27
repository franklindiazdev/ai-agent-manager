//! The keys of agents and their lists of servers, as the database keeps them.

mod common;

use std::fs;

use ai_agent_manager::access::{self, Internet, Site};
use ai_agent_manager::events::Event;
use ai_agent_manager::ssh::{self, Login, SshError};
use common::ssh::{new_key, stored_key};
use common::{Server, start};
use ssh_key::PublicKey;
use tokio::sync::broadcast::Receiver;

/// The public key of a new pair, without the comment, as that of a server is kept.
fn host_key(kind: &str) -> PublicKey {
    PublicKey::from(new_key(kind).public_key().key_data().clone())
}

fn login(text: &str) -> Login {
    Login::parse(text).unwrap()
}

#[track_caller]
fn assert_refused<T: std::fmt::Debug>(done: anyhow::Result<T>, code: &str, message: &str) {
    let error = done.unwrap_err();
    assert_eq!(error.to_string(), message);
    let refusal = error.downcast::<SshError>().unwrap();
    assert_eq!(refusal.code(), code);
}

const NO_AGENT: &str = "This agent is not there.";
const ARCHIVED: &str = "This agent is archived. Restore it first.";
const NO_KEY: &str = "This agent has no key. Make one first.";
const NO_SERVER: &str = "This server is not in the list any more.";

/// That exactly one event has come, about this agent.
#[track_caller]
fn assert_changed(events: &mut Receiver<Event>, agent_id: &str) {
    match events.try_recv().unwrap() {
        Event::AgentChanged { agent_id: changed } => assert_eq!(changed, agent_id),
        other => panic!("{}", serde_json::to_string(&other).unwrap()),
    }
    assert!(events.try_recv().is_err());
}

/// Gives the agent a key and returns it.
async fn give_key(server: &Server, agent_id: &str) -> ssh::Key {
    let key = stored_key(new_key("ecdsa").public_key());
    ssh::save_key(&server.app, agent_id, key.clone())
        .await
        .unwrap();
    key
}

async fn add(server: &Server, agent_id: &str, text: &str) -> anyhow::Result<()> {
    ssh::save_server(
        &server.app,
        agent_id,
        login(text),
        vec![host_key("ed25519")],
    )
    .await
}

async fn archive(server: &Server, agent_id: &str) {
    let path = format!("/api/agents/{agent_id}/archive");
    let (status, answer) = server.post(&path).await;
    assert!(status.is_success(), "{answer}");
}

async fn allow_commands(server: &Server, commands: bool) {
    let id = &server.agent_id;
    let mut access = access::get(&server.app, id).await.unwrap();
    access.commands = commands;
    access::set(&server.app, id, access, false).await.unwrap();
}

async fn allow_internet(server: &Server, internet: Internet, sites: &[&str]) {
    let id = &server.agent_id;
    let mut access = access::get(&server.app, id).await.unwrap();
    access.internet = internet;
    access.sites = sites.iter().map(|it| Site::parse(it).unwrap()).collect();
    access::set(&server.app, id, access, false).await.unwrap();
}

#[tokio::test]
async fn a_key_and_its_servers_are_kept() {
    let server = start().await;
    let (app, id) = (&server.app, &*server.agent_id);
    let empty = ssh::stored(app, id).await.unwrap();
    assert!(empty.key.is_none() && empty.servers.is_empty());
    let mut events = app.events.subscribe();

    let key = give_key(&server, id).await;
    assert_changed(&mut events, id);
    let first = vec![host_key("ed25519"), host_key("ecdsa")];
    ssh::save_server(app, id, login("deploy@example.com"), first.clone())
        .await
        .unwrap();
    assert_changed(&mut events, id);
    let second = vec![host_key("rsa")];
    // A comment of a server's key is not kept.
    let commented = PublicKey::new(second[0].key_data().clone(), "root@example");
    ssh::save_server(app, id, login("me@[2001:db8::1]:2222"), vec![commented])
        .await
        .unwrap();
    assert_changed(&mut events, id);

    let stored = ssh::stored(app, id).await.unwrap();
    assert_eq!(stored.key, Some(key));
    let kept: Vec<_> = stored
        .servers
        .iter()
        .map(|server| (server.login.to_string(), server.host_keys.clone()))
        .collect();
    let expected = [
        ("deploy@example.com".to_owned(), first),
        ("me@[2001:db8::1]:2222".to_owned(), second),
    ];
    assert_eq!(kept, expected);

    let one = stored.servers[0].id.clone();
    let new = vec![host_key("ed25519")];
    ssh::replace_host_keys(app, id, &one, new.clone())
        .await
        .unwrap();
    assert_changed(&mut events, id);
    assert_eq!(
        ssh::stored(app, id).await.unwrap().servers[0].host_keys,
        new
    );
    ssh::remove_server(app, id, &one).await.unwrap();
    assert_changed(&mut events, id);
    assert_eq!(ssh::stored(app, id).await.unwrap().servers.len(), 1);
    ssh::delete_key(app, id).await.unwrap();
    assert_changed(&mut events, id);
    assert!(ssh::stored(app, id).await.unwrap().key.is_none());
}

#[tokio::test]
async fn one_key_for_each_agent() {
    let server = start().await;
    let (app, id) = (&server.app, &*server.agent_id);
    assert_refused(add(&server, id, "me@example.com").await, "no_key", NO_KEY);
    assert_refused(ssh::delete_key(app, id).await, "no_key", NO_KEY);
    assert_refused(
        ssh::stored(app, "none").await.map(drop),
        "not_found",
        NO_AGENT,
    );
    let key = give_key(&server, id).await;
    let mut events = app.events.subscribe();

    let again = stored_key(new_key("ed25519").public_key());
    assert_refused(
        ssh::save_key(app, id, again.clone()).await,
        "has_key",
        "This agent has a key already.",
    );
    assert_refused(
        ssh::save_key(app, "none", again).await,
        "not_found",
        NO_AGENT,
    );
    assert_eq!(ssh::stored(app, id).await.unwrap().key, Some(key));
    assert!(events.try_recv().is_err());

    add(&server, id, "me@example.com").await.unwrap();
    assert_refused(
        add(&server, id, "me@EXAMPLE.com:22").await,
        "server_listed",
        "me@example.com is in the list already.",
    );
    // Another user or port is another login.
    add(&server, id, "git@example.com").await.unwrap();
    add(&server, id, "me@example.com:2222").await.unwrap();
    for i in 3..50 {
        add(&server, id, &format!("me{i}@example.com"))
            .await
            .unwrap();
    }
    assert_refused(
        add(&server, id, "last@example.com").await,
        "too_many_servers",
        "An agent can have at most 50 servers.",
    );
    assert_eq!(ssh::stored(app, id).await.unwrap().servers.len(), 50);

    // The limit is for each agent.
    let other = server.create_agent("other").await;
    give_key(&server, &other).await;
    add(&server, &other, "me@example.com").await.unwrap();
}

#[tokio::test]
async fn deleting_the_key_takes_the_servers_along() {
    let server = start().await;
    let (app, id) = (&server.app, &*server.agent_id);
    let mut private = vec![0; 64];
    getrandom::fill(&mut private).unwrap();
    let mut key = stored_key(new_key("ecdsa").public_key());
    key.blobs.private.clone_from(&private);
    ssh::save_key(app, id, key).await.unwrap();
    add(&server, id, "me@example.com").await.unwrap();
    let is_in_the_files = || {
        ["manager.db", "manager.db-wal"].iter().any(|name| {
            let content = fs::read(app.config.data_dir.join(name)).unwrap();
            content.windows(private.len()).any(|part| part == private)
        })
    };
    assert!(is_in_the_files());

    ssh::delete_key(app, id).await.unwrap();

    assert_eq!(server.number("SELECT count(*) FROM ssh_servers").await, 0);
    assert!(!is_in_the_files());
}

#[tokio::test]
async fn a_grant_needs_a_key_commands_and_an_active_agent() {
    let server = start().await;
    let (app, id) = (&server.app, &*server.agent_id);
    assert!(ssh::grant(app, "none").await.unwrap().is_none());
    allow_internet(&server, Internet::Public, &[]).await;
    allow_commands(&server, true).await;
    assert!(ssh::grant(app, id).await.unwrap().is_none());

    let key = give_key(&server, id).await;
    add(&server, id, "me@example.com").await.unwrap();
    let grant = ssh::grant(app, id).await.unwrap().unwrap();
    assert_eq!(grant.key, key);
    assert_eq!(grant.servers, ssh::stored(app, id).await.unwrap().servers);

    allow_commands(&server, false).await;
    assert!(ssh::grant(app, id).await.unwrap().is_none());
    allow_commands(&server, true).await;
    archive(&server, id).await;
    assert!(ssh::grant(app, id).await.unwrap().is_none());
}

#[tokio::test]
async fn a_grant_has_only_the_servers_that_the_agent_reaches() {
    let server = start().await;
    let (app, id) = (&server.app, &*server.agent_id);
    allow_commands(&server, true).await;
    let key = give_key(&server, id).await;
    let all = [
        "me@example.com",
        "me@example.com:2222",
        "me@git.example.com",
        "me@example.org",
        "me@203.0.113.7",
        "me@2001:db8::1",
    ];
    for login in all {
        add(&server, id, login).await.unwrap();
    }

    for (internet, sites, expected) in [
        (Internet::None, &["example.com:22"][..], None),
        (
            Internet::Sites,
            &["example.com:22"],
            Some(&["me@example.com", "me@git.example.com"][..]),
        ),
        // With internet, it is a grant also if no server is reached.
        (Internet::Sites, &["example.com"], Some(&[])),
        (Internet::Public, &[], Some(&all)),
    ] {
        allow_internet(&server, internet, sites).await;

        let grant = ssh::grant(app, id).await.unwrap();

        let granted = grant.map(|grant| {
            assert_eq!(grant.key, key);
            let logins = grant.servers.iter().map(|it| it.login.to_string());
            logins.collect::<Vec<_>>()
        });
        let expected = expected.map(|logins| logins.iter().map(|&it| it.to_owned()).collect());
        assert_eq!(granted, expected, "{internet:?} {sites:?}");
        // The operator sees all of them.
        assert_eq!(ssh::stored(app, id).await.unwrap().servers.len(), all.len());
    }
}

#[tokio::test]
async fn an_archived_agent_can_only_lose_things() {
    let server = start().await;
    let (app, id) = (&server.app, &*server.agent_id);
    give_key(&server, id).await;
    add(&server, id, "me@example.com").await.unwrap();
    let kept = ssh::stored(app, id).await.unwrap().servers;
    let one = &kept[0].id;
    archive(&server, id).await;

    let key = stored_key(new_key("ecdsa").public_key());
    assert_refused(ssh::save_key(app, id, key).await, "archived", ARCHIVED);
    assert_refused(
        add(&server, id, "git@example.com").await,
        "archived",
        ARCHIVED,
    );
    let new = vec![host_key("ed25519")];
    let replaced = ssh::replace_host_keys(app, id, one, new).await;
    assert_refused(replaced, "archived", ARCHIVED);
    assert_eq!(ssh::stored(app, id).await.unwrap().servers, kept);

    ssh::remove_server(app, id, one).await.unwrap();
    ssh::delete_key(app, id).await.unwrap();
    assert!(ssh::stored(app, id).await.unwrap().key.is_none());
}

#[tokio::test]
async fn another_agent_cannot_name_the_server() {
    let server = start().await;
    let (app, id) = (&server.app, &*server.agent_id);
    give_key(&server, id).await;
    add(&server, id, "me@example.com").await.unwrap();
    let kept = ssh::stored(app, id).await.unwrap().servers;
    let one = &kept[0].id;
    let other = server.create_agent("other").await;
    give_key(&server, &other).await;
    let mut events = app.events.subscribe();

    let removed = ssh::remove_server(app, &other, one).await;
    assert_refused(removed, "not_found", NO_SERVER);
    let new = vec![host_key("ed25519")];
    let replaced = ssh::replace_host_keys(app, &other, one, new).await;
    assert_refused(replaced, "not_found", NO_SERVER);
    assert_eq!(ssh::stored(app, id).await.unwrap().servers, kept);
    assert!(events.try_recv().is_err());
}
