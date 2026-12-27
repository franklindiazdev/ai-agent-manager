//! The routes for the key of an agent and its servers. No test here leaves this computer,
//! and none opens its TPM.

mod common;

use std::fs;
use std::net::{SocketAddr, TcpListener};
use std::process::Command;
use std::sync::Arc;
use std::thread;

use ai_agent_manager::access::{self, Internet, Site};
use ai_agent_manager::chat::Chats;
use ai_agent_manager::sandbox::{Gate, Reach};
use ai_agent_manager::ssh::{self, Login, SshError};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use common::ssh::{Sshd, SwTpm, new_key};
use common::{PATIENCE, SAVE_EVERY, Server, start, start_as};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use ssh_key::{HashAlg, PublicKey};
use tempfile::TempDir;

const NO_TPM: &str = "This computer has no TPM that the app can find.";
const ADDRESS: &str = "Not reachable: an address needs All public sites.";
/// Long enough that no answer has them by chance.
const PUBLIC_BLOB: &[u8] = b"\x00\x58the public part of a key, as the TPM gave it out";
const PRIVATE_BLOB: &[u8] = b"\x00\x8ethe private part of a key, which only its TPM reads";

fn path(agent_id: &str, rest: &str) -> String {
    format!("/api/agents/{agent_id}/ssh{rest}")
}

fn host_key() -> PublicKey {
    PublicKey::from(new_key("ed25519").public_key().key_data().clone())
}

/// Gives the agent a key without a TPM, and returns its line for `authorized_keys`.
async fn give_key(server: &Server) -> String {
    let data = new_key("ecdsa").public_key().key_data().clone();
    let public = PublicKey::new(data, "webmaster@ai-agent-manager");
    let line = public.to_openssh().unwrap();
    let blobs = ssh::Blobs {
        public: PUBLIC_BLOB.to_vec(),
        private: PRIVATE_BLOB.to_vec(),
    };
    let key = ssh::Key { public, blobs };
    let saved = ssh::save_key(&server.app, &server.agent_id, key);
    saved.await.unwrap();
    line
}

async fn save_server(server: &Server, text: &str, host_keys: Vec<PublicKey>) {
    let login = Login::parse(text).unwrap();
    let saved = ssh::save_server(&server.app, &server.agent_id, login, host_keys);
    saved.await.unwrap();
}

async fn shown(server: &Server) -> Value {
    let (status, shown) = server.get(&path(&server.agent_id, "")).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    shown
}

fn server_ids(shown: &Value) -> Vec<String> {
    let servers = shown["servers"].as_array().unwrap();
    servers.iter().map(|s| common::text(&s["id"])).collect()
}

#[track_caller]
fn assert_refused(answer: (StatusCode, Value), status: u16, code: &str, message: &str) {
    let expected = (status, json!({ "code": code, "message": message }));
    assert_eq!((answer.0.as_u16(), answer.1), expected);
}

fn assert_no_blobs(answer: &str) {
    for blob in [PUBLIC_BLOB, PRIVATE_BLOB] {
        let hex: String = blob.iter().map(|byte| format!("{byte:02x}")).collect();
        let written = [
            String::from_utf8_lossy(&blob[2..]).into_owned(),
            hex.to_uppercase(),
            hex,
            STANDARD_NO_PAD.encode(blob),
            URL_SAFE_NO_PAD.encode(blob),
            format!("{blob:?}").replace(' ', ""),
        ];
        for written in written {
            assert!(!answer.contains(&written), "{answer}");
        }
    }
}

#[tokio::test]
async fn an_agent_begins_without_a_key() {
    let server = start().await;

    let empty = json!({ "public_key": null, "servers": [] });
    assert_eq!(shown(&server).await, empty);

    let unknown = server.get(&path("nobody", "")).await;
    assert_refused(unknown, 404, "not_found", "This agent is not there.");

    let url = format!("{}{}", server.url, path(&server.agent_id, ""));
    for method in [Method::GET, Method::POST] {
        let url = match method {
            Method::GET => url.clone(),
            _ => format!("{url}/key"),
        };
        let response = server.client.request(method, url).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn no_tpm_is_a_conflict() {
    let server = start().await;

    let made = server.post(&path(&server.agent_id, "/key")).await;

    assert_refused(made, 409, "no_tpm", NO_TPM);
    assert_eq!(shown(&server).await["public_key"], Value::Null);
}

#[tokio::test]
async fn a_stored_key_is_shown() {
    let server = start().await;
    let line = give_key(&server).await;
    let keys = [host_key(), host_key()];
    save_server(&server, "deploy@example.com", keys.to_vec()).await;
    save_server(&server, "git@example.com:2222", vec![host_key()]).await;

    let answer = shown(&server).await;

    assert_eq!(answer["public_key"], line.as_str());
    assert!(line.ends_with(" webmaster@ai-agent-manager"), "{line}");
    let fingerprints = keys.map(|key| {
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        json!({ "kind": "ED25519", "fingerprint": fingerprint })
    });
    assert_eq!(answer["servers"][0]["login"], "deploy@example.com");
    assert_eq!(answer["servers"][0]["host_keys"], json!(fingerprints));
    assert_eq!(answer["servers"][1]["login"], "git@example.com:2222");

    let ids = server_ids(&answer);
    let key = path(&server.agent_id, "/key");
    let of_server = path(&server.agent_id, &format!("/servers/{}", ids[0]));
    let requests = [
        (Method::GET, path(&server.agent_id, ""), None),
        (Method::POST, key.clone(), None),
        (
            Method::POST,
            path(&server.agent_id, "/servers"),
            // Refused without asking anyone, whatever else goes wrong.
            Some(json!({ "server": "me@192.168.1.5" })),
        ),
        (Method::DELETE, of_server.clone(), None),
        (Method::POST, format!("{of_server}/look-up"), None),
        (Method::DELETE, key, None),
    ];
    for (method, path, body) in requests {
        let response = server.request(method, &path, body).await;
        assert_no_blobs(&response.text().await.unwrap());
    }
}

#[tokio::test]
async fn each_server_says_whether_it_is_reached() {
    let server = start().await;
    give_key(&server).await;
    for login in ["deploy@example.com", "me@203.0.113.7"] {
        save_server(&server, login, vec![host_key()]).await;
    }
    let not_included = "Not reachable: Internet doesn't include example.com:22.";

    for (internet, site, expected) in [
        (Internet::Public, "example.com", [None, None]),
        (Internet::Sites, "example.com:22", [None, Some(ADDRESS)]),
        (
            Internet::Sites,
            "example.com",
            [Some(not_included), Some(ADDRESS)],
        ),
        (
            Internet::None,
            "example.com:22",
            [Some(not_included), Some(ADDRESS)],
        ),
    ] {
        let mut access = access::get(&server.app, &server.agent_id).await.unwrap();
        access.internet = internet;
        access.sites = vec![Site::parse(site).unwrap()];
        let set = access::set(&server.app, &server.agent_id, access, false);
        set.await.unwrap();

        let answer = shown(&server).await;

        let reached = [0, 1].map(|index| answer["servers"][index]["not_reached"].as_str());
        assert_eq!(reached, expected, "{internet:?} {site}");
    }
}

#[tokio::test]
async fn refusals_have_a_status_and_a_code() {
    let server = start().await;
    let agent = &server.agent_id;
    let (key, servers) = (path(agent, "/key"), path(agent, "/servers"));
    let add = |text: &str| {
        let body = Some(json!({ "server": text }));
        server.send(Method::POST, &servers, body)
    };
    let no_key = "This agent has no key. Make one first.";
    let no_server = "This server is not in the list any more.";

    let write = "Write the user and the server, such as deploy@example.com.";
    assert_refused(add("example.com").await, 422, "invalid_server", write);
    assert_refused(add("me@192.168.1.5").await, 409, "no_key", no_key);
    let deleted = server.send(Method::DELETE, &key, None).await;
    assert_refused(deleted, 409, "no_key", no_key);

    give_key(&server).await;
    let local = "192.168.1.5:22 is in the local network or not public. Commands cannot reach it.";
    assert_refused(add("me@192.168.1.5").await, 422, "invalid_server", local);
    let made = server.post(&key).await;
    assert_refused(made, 409, "has_key", "This agent has a key already.");
    // The name is one that nobody has, in case it is looked up after all.
    save_server(&server, "deploy@example.invalid", vec![host_key()]).await;
    let listed = "deploy@example.invalid is in the list already.";
    let again = add("deploy@example.invalid").await;
    assert_refused(again, 409, "server_listed", listed);
    for number in 1..50 {
        let login = format!("user{number}@example.invalid");
        save_server(&server, &login, vec![host_key()]).await;
    }
    let too_many = "An agent can have at most 50 servers.";
    let one_more = add("one-more@example.invalid").await;
    assert_refused(one_more, 409, "too_many_servers", too_many);

    for body in [json!({}), json!({ "server": 7 })] {
        let answer = server.send(Method::POST, &servers, Some(body)).await;
        let message = "The request body is not valid.";
        assert_refused(answer, 422, "invalid_server", message);
    }

    let unknown = path(agent, "/servers/nothing");
    let removed = server.send(Method::DELETE, &unknown, None).await;
    assert_refused(removed, 404, "not_found", no_server);
    let looked_up = server.post(&format!("{unknown}/look-up")).await;
    assert_refused(looked_up, 404, "not_found", no_server);

    let first = server_ids(&shown(&server).await).remove(0);
    let first = path(agent, &format!("/servers/{first}"));
    let archive = format!("/api/agents/{agent}/archive");
    assert!(server.post(&archive).await.0.is_success());
    let archived = "This agent is archived. Restore it first.";
    assert_refused(server.post(&key).await, 409, "archived", archived);
    let added = add("new@example.invalid").await;
    assert_refused(added, 409, "archived", archived);
    let looked_up = server.post(&format!("{first}/look-up")).await;
    assert_refused(looked_up, 409, "archived", archived);
    // What it has can still be taken from it.
    let (status, left) = server.send(Method::DELETE, &first, None).await;
    assert_eq!(status, StatusCode::OK, "{left}");
    assert_eq!(server_ids(&left).len(), 49);

    let no_agent = "This agent is not there.";
    for (method, rest, body) in [
        (Method::POST, "/key", None),
        (Method::DELETE, "/key", None),
        (
            Method::POST,
            "/servers",
            Some(json!({ "server": "me@example.invalid" })),
        ),
        (Method::DELETE, "/servers/nothing", None),
        (Method::POST, "/servers/nothing/look-up", None),
    ] {
        let answer = server.send(method, &path("nobody", rest), body).await;
        assert_refused(answer, 404, "not_found", no_agent);
    }
}

/// Whoever is behind this name is the app itself. Nobody has the name, in case it is looked
/// up after all.
#[tokio::test]
async fn the_app_is_not_a_server() {
    let server = start_as(Chats::with_times(PATIENCE, PATIENCE, SAVE_EVERY), |app| {
        let config = Arc::get_mut(&mut app.config).unwrap();
        config.allowed_hosts = vec!["manager.invalid".to_owned()];
    })
    .await;
    give_key(&server).await;

    let body = Some(json!({ "server": "me@manager.invalid" }));
    let path = path(&server.agent_id, "/servers");
    let added = server.send(Method::POST, &path, body).await;

    let message = "manager.invalid:22 is this app. Commands cannot reach it.";
    assert_refused(added, 422, "invalid_server", message);
    assert_eq!(shown(&server).await["servers"], json!([]));
}

#[tokio::test]
async fn the_key_goes_with_its_servers() {
    let server = start().await;
    let empty = json!({ "public_key": null, "servers": [] });
    let key = path(&server.agent_id, "/key");
    for archived in [false, true] {
        give_key(&server).await;
        save_server(&server, "deploy@example.com", vec![host_key()]).await;
        if archived {
            let archive = format!("/api/agents/{}/archive", server.agent_id);
            assert!(server.post(&archive).await.0.is_success());
        }

        let (status, answer) = server.send(Method::DELETE, &key, None).await;

        assert_eq!((status, &answer), (StatusCode::OK, &empty));
        assert_eq!(shown(&server).await, empty);
    }
}

/// A gate for which `example.com` is this port of this computer.
fn gate(port: u16) -> Gate {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    Gate::with_lookup(Reach::Public, Vec::new(), move |_, _| vec![(address, true)])
}

#[track_caller]
fn assert_no_host_key(done: anyhow::Result<()>) {
    let error = done.unwrap_err();
    let message = "example.com:22 gave no key of an SSH server. Check the name and the port.";
    assert_eq!(error.to_string(), message);
    assert_eq!(error.downcast::<SshError>().unwrap().code(), "no_host_key");
}

#[tokio::test]
async fn a_server_without_a_key_of_ssh_is_not_added_or_changed() {
    let server = start().await;
    give_key(&server).await;
    let (app, agent) = (&server.app, &server.agent_id);
    // It ends each connection at once.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || listener.incoming().for_each(drop));

    let added = ssh::add_server(app, agent, "deploy@example.com", &gate(port)).await;
    assert_no_host_key(added);
    assert_eq!(shown(&server).await["servers"], json!([]));

    save_server(&server, "deploy@example.com", vec![host_key()]).await;
    let before = shown(&server).await;
    let id = server_ids(&before).remove(0);
    let looked_up = ssh::look_up_again(app, agent, &id, &gate(port)).await;
    assert_no_host_key(looked_up);
    assert_eq!(shown(&server).await, before);
}

#[tokio::test]
#[ignore = "needs sshd"]
async fn a_server_is_added_with_its_key_and_looked_up_again() {
    let server = start().await;
    give_key(&server).await;
    let (app, agent) = (&server.app, &server.agent_id);
    let sshd = Sshd::start("", "true");
    let port = sshd.address().port();
    let fingerprint = || sshd.host_key().fingerprint(HashAlg::Sha256).to_string();
    let first = fingerprint();

    let (one, two) = (gate(port), gate(port));
    let (one, two) = tokio::join!(
        ssh::add_server(app, agent, "deploy@example.com", &one),
        ssh::add_server(app, agent, "deploy@example.com", &two),
    );

    // The check when it is stored decides.
    let refused = [one, two].into_iter().filter_map(Result::err);
    let codes: Vec<_> = refused
        .map(|error| error.downcast::<SshError>().unwrap().code())
        .collect();
    assert_eq!(codes, ["server_listed"]);
    let added = shown(&server).await;
    let keys = json!([{ "kind": "ED25519", "fingerprint": first }]);
    assert_eq!(added["servers"][0]["host_keys"], keys);
    assert_eq!(server_ids(&added).len(), 1);

    sshd.new_host_key();
    let id = server_ids(&added).remove(0);
    let again = gate(port);
    ssh::look_up_again(app, agent, &id, &again).await.unwrap();

    let keys = json!([{ "kind": "ED25519", "fingerprint": fingerprint() }]);
    assert_eq!(shown(&server).await["servers"][0]["host_keys"], keys);
}

#[tokio::test]
#[ignore = "needs swtpm"]
async fn a_new_key_is_made_in_the_tpm() {
    let tpm = SwTpm::start();
    let device = tpm.device().to_owned();
    let server = start_as(Chats::with_times(PATIENCE, PATIENCE, SAVE_EVERY), |app| {
        Arc::get_mut(&mut app.config).unwrap().tpm = device;
    })
    .await;
    // The app gives no agent such a name, but the line has to stay one line all the same.
    server
        .execute("UPDATE agents SET name = 'Web  master' || char(13, 10) || 'ssh-rsa \"ü\"'")
        .await;
    let key = path(&server.agent_id, "/key");

    let (one, two) = tokio::join!(server.post(&key), server.post(&key));

    let (made, refused) = match one.0 {
        StatusCode::OK => (one, two),
        _ => (two, one),
    };
    assert_eq!(made.0, StatusCode::OK, "{}", made.1);
    assert_refused(refused, 409, "has_key", "This agent has a key already.");
    assert_eq!(shown(&server).await, made.1);
    let line = common::text(&made.1["public_key"]);
    assert!(line.starts_with("ecdsa-sha2-nistp256 "), "{line}");
    let comment = "Web  master  ssh-rsa \"ü\"@ai-agent-manager";
    assert!(line.ends_with(&format!(" {comment}")), "{line}");
    assert!(!line.contains(char::is_control), "{line}");

    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("authorized_keys");
    fs::write(&file, format!("{line}\n")).unwrap();
    let keygen = Command::new("ssh-keygen")
        .args(["-l", "-f"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(keygen.status.success(), "{keygen:?}");
    let listed = String::from_utf8(keygen.stdout).unwrap();
    assert_eq!(listed.lines().count(), 1, "{listed}");
    assert!(listed.ends_with("@ai-agent-manager (ECDSA)\n"), "{listed}");

    let (status, left) = server.send(Method::DELETE, &key, None).await;
    assert_eq!(status, StatusCode::OK, "{left}");
    assert_eq!(server.post(&key).await.0, StatusCode::OK);
}
