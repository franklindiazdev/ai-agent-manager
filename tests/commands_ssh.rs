//! The key for SSH in commands of agents: what they find of it in their sandbox, and what
//! the agent and the operator hear of its use. `tests/commands.rs` says what these tests
//! need.

use std::fs::{self, File, Permissions};
use std::future::ready;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ai_agent_manager::access::Internet;
use ai_agent_manager::commands::{self, Job, Limit, Program};
use ai_agent_manager::documents::{Converter, Format};
use ai_agent_manager::sandbox::{Gate, Reach, Visit};
use ai_agent_manager::ssh::{self, Grant, Keeper, Login, Server, known_hosts, shown};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use signature::Signer;
use ssh_key::{PrivateKey, PublicKey, Signature};
use tokio::net::TcpListener;
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;

use common::commands::{Agent, assert_goes};
use common::ssh::{new_key, stored_key};
use common::tools::{Caller, answer, answered, call_to, parts_with};
use common::{Chat, PATIENCE};

mod common;

const SOCKET: &str = "/run/manager/ssh-agent.sock";
const NO_BIND: &str =
    "the program did not say which server it is, as OpenSSH does since version 8.9";
/// What the app says before it asks a TPM, because of the parts of `stored_key`.
const DAMAGED: &str = "The stored key is damaged. Delete it and make a new one.";
const SESSION: [u8; 64] = [7; 64];
/// For a command: prints what `ssh` takes from its configuration about agents and the
/// proxy. What comes after it is put before `ssh`.
const SETTINGS: &str = "settings() {
         \"$@\" ssh -G git.example 2> /dev/null | grep '^identityagent \\|^proxycommand ' | sort
     }";
const PROXY: &str = "proxycommand /opt/agent/bin/ai-agent-manager connect %h %p\n";

// What a command finds

/// Lets the agent use its key, but signs nothing.
struct TestKeeper(Arc<Grant>);

impl Keeper for TestKeeper {
    fn grant(&self) -> BoxFuture<'_, anyhow::Result<Option<Grant>>> {
        ready(Ok(Some(Grant::clone(&self.0)))).boxed()
    }

    fn sign<'a>(&'a self, _: &'a Grant, _: &'a [u8]) -> BoxFuture<'a, Result<Signature, String>> {
        ready(Err("not in this test".to_owned())).boxed()
    }
}

/// A key and two servers, one of them with a port of its own.
fn grant() -> Arc<Grant> {
    let server = |login: &str, kind| Server {
        id: login.to_owned(),
        login: Login::parse(login).unwrap(),
        host_keys: vec![new_key(kind).public_key().clone()],
    };
    Arc::new(Grant {
        key: stored_key(new_key("ecdsa").public_key()),
        servers: vec![
            server("deploy@example.com", "ed25519"),
            server("git@git.example:2222", "ecdsa"),
        ],
    })
}

fn ssh_agent(grant: &Arc<Grant>) -> ssh::Agent {
    ssh::Agent::new(TestKeeper(grant.clone()), &grant.servers)
}

#[tokio::test]
async fn a_command_gets_the_agent_and_the_host_keys() {
    let agent = Agent::new();
    let grant = grant();
    let mut job = agent.job(&format!(
        "{SETTINGS}
         echo $SSH_AUTH_SOCK
         ssh-add -L
         settings
         settings env -i
         cat /etc/ssh/ssh_known_hosts"
    ));
    job.ssh = Some(ssh_agent(&grant));

    let finished = agent.finish(job).await;

    let key = grant.key.public.to_openssh().unwrap();
    let hosts = known_hosts(&grant.servers);
    // With the variable, `ssh` needs nothing else to find the socket.
    let expected = format!(
        "{SOCKET}\n{}\n{PROXY}identityagent {SOCKET}\n{PROXY}{hosts}",
        key.trim_end()
    );
    assert_eq!(finished.output, expected);
    assert!(hosts.contains("\n[git.example]:2222 ecdsa-"), "{hosts}");
    assert!(finished.ssh.is_empty(), "{finished:?}");
    assert_unused(&grant).await;
}

/// Once a command is over, nothing of the app has what it needs to use the key.
async fn assert_unused(grant: &Arc<Grant>) {
    assert_goes("the SSH agent", || Arc::strong_count(grant) > 1).await;
}

/// The command hands its connection to one of another agent, which has no key and goes on
/// after it. It also hands over its output. So `run` is not done for another second, in which
/// the other one says in that output that the connection has closed.
///
/// `connects` are lines of Python that connect `shared`, and `asks` is what gets an answer
/// there, also in Python.
fn hands_over(agent: &Agent, connects: &str, asks: &str) -> (Job, Job) {
    let job = agent.job(&format!(
        "until [ -e handed ]; do sleep 0.01; done
         python3 -c '
import os, socket
shared = socket.socket(socket.AF_UNIX)
{connects}
other = socket.socket(socket.AF_UNIX)
other.connect(\"handed\")
socket.send_fds(other, [b\"x\"], [shared.fileno(), 1])
print(other.recv(10).decode())'"
    ));
    // In the same folder.
    let other = Agent::of(&agent.root, "another-agent");
    let takes_over = other.job(&format!(
        "python3 -c '
import os, socket, time
server = socket.socket(socket.AF_UNIX)
server.bind(\"new\")
server.listen()
os.rename(\"new\", \"handed\")
command, _ = server.accept()
_, (shared, output), _, _ = socket.recv_fds(command, 1, 2)
shared = socket.socket(fileno=shared)
def answers():
    try:
        shared.sendall({asks})
        return len(shared.recv(4096)) > 0
    except OSError:
        return False
if answers():
    command.sendall(b\"it answers\")
while answers():
    time.sleep(0.001)
os.write(output, b\"closed\\n\")'"
    ));
    (job, takes_over)
}

#[tokio::test]
async fn a_connection_that_was_handed_over_closes_with_the_command() {
    let agent = Agent::new();
    let grant = grant();
    let connects = "shared.connect(os.environ[\"SSH_AUTH_SOCK\"])";
    let (mut job, takes_over) = hands_over(&agent, connects, "bytes([0, 0, 0, 1, 11])");
    job.ssh = Some(ssh_agent(&grant));

    let (finished, _) = tokio::join!(agent.finish(job), agent.finish(takes_over));

    assert_eq!(finished.output, "it answers\nclosed\n");
    assert_unused(&grant).await;
}

/// Such as one with an open login in it, which would be of use without the key.
#[tokio::test]
async fn a_connection_to_a_server_that_was_handed_over_closes_with_the_command() {
    let agent = Agent::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = listener.local_addr().unwrap();
    let connects = "shared.connect(\"/run/manager/proxy.sock\")
shared.sendall(b\"CONNECT git.example:22 HTTP/1.1\\r\\n\\r\\n\")
shared.recv(4096)";
    let (mut job, takes_over) = hands_over(&agent, connects, "b\"ping\"");
    let gate = Gate::with_lookup(Reach::Public, Vec::new(), move |_, _| vec![(server, true)]);
    job.gate = Some(gate);
    // Gives back what it gets, until the app closes the connection.
    let echoes = async {
        let (mut client, _) = listener.accept().await.unwrap();
        let (mut from_client, mut to_client) = client.split();
        let _ = tokio::io::copy(&mut from_client, &mut to_client).await;
        Instant::now()
    };

    let finishes = async {
        let finished = agent.finish(job).await;
        (finished, Instant::now())
    };
    let ((finished, end), _, closed) = tokio::join!(finishes, agent.finish(takes_over), echoes);

    assert_eq!(finished.output, "it answers\nclosed\n");
    // Nothing for this connection was left when `run` was done.
    assert!(closed < end);
    let visit = Visit {
        target: "git.example:22".to_owned(),
        refused: None,
    };
    assert_eq!(finished.visits, [visit]);
}

/// A command that keeps a connection to the SSH agent open.
fn connected(agent: &Agent, grant: &Arc<Grant>) -> Job {
    let mut job = agent.job(
        "python3 -c '
import os, socket, time
agent = socket.socket(socket.AF_UNIX)
agent.connect(os.environ[\"SSH_AUTH_SOCK\"])
agent.sendall(bytes([0, 0, 0, 1, 11]))
agent.recv(1)
open(\"connected\", \"w\").close()
time.sleep(60)'",
    );
    job.ssh = Some(ssh_agent(grant));
    job
}

#[tokio::test]
async fn the_key_is_unused_after_a_command_was_stopped() {
    let (agent, grant, stop) = (Agent::new(), grant(), CancellationToken::new());
    let stops = async {
        agent.wait_for("connected").await;
        assert!(Arc::strong_count(&grant) > 1);
        stop.cancel();
    };

    let job = connected(&agent, &grant);
    let (finished, ()) = tokio::join!(commands::run(&agent.config, job, &stop), stops);

    assert!(finished.unwrap().stopped);
    assert_unused(&grant).await;
}

#[tokio::test]
async fn the_key_is_unused_after_the_time_limit_of_a_command() {
    let (agent, grant) = (Agent::new(), grant());
    let mut job = connected(&agent, &grant);
    job.time_limit = Duration::from_secs(1);

    let finished = agent.finish(job).await;

    assert!(matches!(finished.limit, Some(Limit::Time(_))));
    // Otherwise there was no connection that could have stayed.
    assert!(agent.work_dir.join("connected").exists());
    assert_unused(&grant).await;
}

#[tokio::test]
async fn the_key_is_unused_after_a_command_did_not_start() {
    let (mut agent, grant) = (Agent::new(), grant());
    // It ends at once, when the socket is there already.
    agent.config.self_bin = "/usr/bin/false".into();

    let refusal = agent.refusal(connected(&agent, &grant)).await;

    assert!(
        refusal.starts_with("the sandbox did not start"),
        "{refusal}"
    );
    assert_unused(&grant).await;
}

/// Also if whoever starts them gives them one.
#[tokio::test]
async fn a_page_and_a_document_get_nothing_of_the_key() {
    let agent = Agent::new();
    let grant = grant();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = listener.local_addr().unwrap();
    let mut page = agent.job("");
    page.program = Program::Page {
        url: "http://shop.example/".to_owned(),
        start: 0,
        browser: false,
    };
    let gate = Gate::with_lookup(Reach::Public, Vec::new(), move |_, _| vec![(server, true)]);
    page.gate = Some(gate);
    page.ssh = Some(ssh_agent(&grant));
    let looks = async {
        // Now the reader runs. It gets no answer, which does not matter here.
        let _client = listener.accept().await.unwrap();
        let mut runs = fs::read_dir(&agent.config.runtime_dir).unwrap();
        let folder = runs.next().unwrap().unwrap().path();
        assert!(folder.join("channel/proxy.sock").exists());
        assert!(!folder.join("channel/ssh-agent.sock").exists());
        assert!(!folder.join("etc/ssh/ssh_known_hosts").exists());
        assert_eq!(Arc::strong_count(&grant), 1);
    };
    tokio::join!(agent.finish(page), looks);

    // In the place of the converter, which sees what a document could use.
    let converter = agent.root.join("converter");
    fs::create_dir(&converter).unwrap();
    let program = converter.join("program");
    let script = "#!/usr/bin/bash\nls /run/manager /etc/ssh; echo ${SSH_AUTH_SOCK-no variable}\n";
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, Permissions::from_mode(0o700)).unwrap();
    let mut document = agent.job("");
    document.folders.clear();
    document.program = Program::Document {
        document: File::open(&program).unwrap(),
        format: Format::Word,
        converter: Converter {
            program,
            folder: Some(converter),
        },
    };
    document.ssh = Some(ssh_agent(&grant));

    let finished = agent.finish(document).await;

    let expected = "/etc/ssh:\nssh_config\n\n/run/manager:\ndocument.json\nstart.json\n\
                    no variable\n";
    assert_eq!(finished.output, expected);
}

/// Such as one with a key that the agent has made in its home.
#[tokio::test]
async fn an_agent_of_its_own_is_asked_instead() {
    let agent = Agent::new();
    let mut job = agent.job(&format!(
        "{SETTINGS}
         eval $(ssh-agent) > /dev/null
         ssh-keygen -q -t ed25519 -N '' -C own -f own
         ssh-add -q own
         ssh-add -L | cut -d ' ' -f 3
         settings
         ssh-agent -k > /dev/null"
    ));
    job.ssh = Some(ssh_agent(&grant()));

    let finished = agent.finish(job).await;

    assert_eq!(finished.output, format!("own\n{PROXY}"));
}

#[tokio::test]
async fn the_socket_cannot_be_replaced() {
    let agent = Agent::new();
    let mut job = agent.job(
        "touch own
         rm -f $SSH_AUTH_SOCK 2> /dev/null || echo kept
         mv $SSH_AUTH_SOCK ~/moved 2> /dev/null || echo kept
         mv -f own $SSH_AUTH_SOCK 2> /dev/null || echo kept
         ln -sf /tmp/own $SSH_AUTH_SOCK 2> /dev/null || echo kept
         ssh-add -L > /dev/null && echo works",
    );
    job.ssh = Some(ssh_agent(&grant()));

    let finished = agent.finish(job).await;

    assert_eq!(finished.output, "kept\nkept\nkept\nkept\nworks\n");
}

#[tokio::test]
async fn without_a_key_nothing_is_there() {
    let agent = Agent::new();
    let command = format!(
        "{SETTINGS}
         ls /run/manager /etc/ssh
         echo ${{SSH_AUTH_SOCK-no variable}}
         settings
         settings env -i
         cat /etc/ssh/ssh_config"
    );

    let finished = agent.run(&command).await;

    let expected = format!(
        "/etc/ssh:\nssh_config\n\n/run/manager:\ncommand\nstart.json\n\
         no variable\n{PROXY}{PROXY}\
         Host *\n    ProxyCommand /opt/agent/bin/ai-agent-manager connect %h %p\n"
    );
    assert_eq!(finished.output, expected);
    assert!(finished.ssh.is_empty(), "{finished:?}");
}

/// The path of the socket has a limit on Linux. Whoever makes a key later must not lose all
/// commands with that, so it counts from the start.
#[tokio::test]
async fn the_folder_of_the_app_leaves_room_for_the_socket() {
    let mut agent = Agent::new();
    let below = format!("/{}/channel/ssh-agent.sock", "x".repeat(32));
    let room = 107 - below.len() - agent.root.as_os_str().len() - "/".len();
    let mut job = agent.job("ssh-add -L | wc -l");
    job.ssh = Some(ssh_agent(&grant()));
    agent.config.runtime_dir = agent.root.join("r".repeat(room));

    assert_eq!(agent.finish(job).await.output, "1\n");

    agent.config.runtime_dir = agent.root.join("r".repeat(room + 1));
    let refusal = agent.refusal(agent.job("true")).await;
    assert!(refusal.contains("too long for a Unix socket"), "{refusal}");
}

// What the agent and the operator hear

impl Chat {
    async fn with_commands() -> Chat {
        let chat = Chat::start().await;
        // The key only counts for servers that the agent reaches. Nothing here connects to
        // one.
        chat.allow(Internet::Public, true).await;
        chat
    }

    /// Gives the agent a key, whose parts for the TPM are of no use.
    async fn give_key(&self) -> PublicKey {
        let key = stored_key(new_key("ecdsa").public_key());
        let public = key.public.clone();
        let saved = ssh::save_key(&self.app, &self.agent_id, key);
        saved.await.unwrap();
        public
    }

    /// Something in the working folder of the agent.
    fn folder(&self, name: &str) -> PathBuf {
        let home = &self.app.config.home_dir;
        home.join("Agents/webmaster").join(name)
    }

    /// What the operator sees of the use of the key in the last step.
    async fn uses(&self) -> Value {
        let step = self.steps().await.pop().unwrap();
        self.detail(&step).await["ssh"].take()
    }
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

/// A command that sends these messages to the SSH agent, all over one connection, and
/// prints the answers.
fn asks(messages: &[&[u8]]) -> String {
    let hex = |message: &&[u8]| -> String {
        let bytes = string(message);
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    };
    let messages: Vec<String> = messages.iter().map(hex).collect();
    format!(
        "python3 -c '
import os, socket
agent = socket.socket(socket.AF_UNIX)
agent.connect(os.environ[\"SSH_AUTH_SOCK\"])
answers = agent.makefile(\"rb\")
for message in \"{}\".split():
    agent.sendall(bytes.fromhex(message))
    print(answers.read(int.from_bytes(answers.read(4))).hex())'",
        messages.join(" ")
    )
}

/// The bytes with their length before them, as SSH writes them.
fn string(bytes: &[u8]) -> Vec<u8> {
    let length = u32::try_from(bytes.len()).unwrap();
    [&length.to_be_bytes(), bytes].concat()
}

/// What `ssh` says about the server once it is connected.
fn bind(host: &PrivateKey) -> Vec<u8> {
    let signature = Vec::try_from(host.try_sign(&SESSION).unwrap()).unwrap();
    [
        &[27][..],
        &string(b"session-bind@openssh.com"),
        &string(&host.public_key().to_bytes().unwrap()),
        &string(&SESSION),
        &string(&signature),
        &[0],
    ]
    .concat()
}

/// A request to sign a login.
fn login(own: &PublicKey, user: &str) -> Vec<u8> {
    let key = string(&own.to_bytes().unwrap());
    let data = [
        &string(&SESSION)[..],
        &[50],
        &string(user.as_bytes()),
        &string(b"ssh-connection"),
        &string(b"publickey"),
        &[1],
        &string(b"ecdsa-sha2-nistp256"),
        &key,
    ]
    .concat();
    [&[13][..], &key, &string(&data), &[0; 4]].concat()
}

#[tokio::test]
async fn the_operator_and_the_agent_see_a_refusal() {
    let chat = Chat::with_commands().await;
    let caller = chat.caller().await;

    let without = run(&caller, "echo no key").await;
    assert_eq!(without, ("no key\n".to_owned(), Vec::new()));
    assert_eq!(chat.uses().await, json!([]));

    let own = chat.give_key().await;
    // Twice, which is one refusal.
    let request = login(&own, "root");
    let (output, after) = run(&caller, &asks(&[&request, &request])).await;
    assert_eq!(output, "05\n05\n");
    assert_eq!(after, [format!("SSH refused: {NO_BIND}")]);
    let expected = json!([{ "login": null, "refused": NO_BIND }]);
    assert_eq!(chat.uses().await, expected);
}

/// It reaches no server, so its key could only help another agent that shares a folder.
#[tokio::test]
async fn without_internet_a_command_gets_nothing_of_the_key() {
    let chat = Chat::with_commands().await;
    let (app, id) = (&chat.app, &chat.agent_id);
    chat.give_key().await;
    let server = Login::parse("deploy@example.com").unwrap();
    let host_keys = vec![new_key("ed25519").public_key().clone()];
    ssh::save_server(app, id, server, host_keys).await.unwrap();
    let caller = chat.caller().await;
    let command = "ls /run/manager /etc/ssh; echo ${SSH_AUTH_SOCK-no variable}";

    let (with, _) = run(&caller, command).await;
    chat.allow(Internet::None, true).await;
    let (without, _) = run(&caller, command).await;

    let expected = format!(
        "/etc/ssh:\nssh_config\nssh_known_hosts\n\n\
         /run/manager:\ncommand\nproxy.sock\nssh-agent.sock\nstart.json\n{SOCKET}\n"
    );
    assert_eq!(with, expected);
    let expected = "/etc/ssh:\nssh_config\n\n/run/manager:\ncommand\nstart.json\n\
                    no variable\n";
    assert_eq!(without, expected);
}

#[tokio::test]
async fn each_request_is_judged_by_what_the_agent_may_do_then() {
    let chat = Chat::with_commands().await;
    let (app, id) = (&chat.app, &chat.agent_id);
    let own = chat.give_key().await;
    let host = new_key("ed25519");
    let server = Login::parse("deploy@example.com").unwrap();
    let host_keys = vec![host.public_key().clone()];
    ssh::save_server(app, id, server, host_keys).await.unwrap();
    let caller = chat.caller().await;
    let logs_in = asks(&[&bind(&host), &login(&own, "deploy")]);
    let command = format!(
        "{logs_in}; ssh-add -L | wc -l
         touch first; until [ -e removed ]; do sleep 0.01; done
         {logs_in}; ssh-add -L | wc -l
         touch second; until [ -e deleted ]; do sleep 0.01; done
         ssh-add -L"
    );

    let call = call_to("command_run", json!({ "command": command }));
    let call = caller.begin(call).await;
    let made = async |name: &str| {
        let start = Instant::now();
        while !chat.folder(name).exists() {
            assert!(start.elapsed() < PATIENCE, "there is no {name}");
            sleep(Duration::from_millis(5)).await;
        }
    };
    made("first").await;
    let server_id = ssh::stored(app, id).await.unwrap().servers.remove(0).id;
    ssh::remove_server(app, id, &server_id).await.unwrap();
    fs::write(chat.folder("removed"), "").unwrap();
    made("second").await;
    ssh::delete_key(app, id).await.unwrap();
    fs::write(chat.folder("deleted"), "").unwrap();
    let (output, after) = parts(&answer(&answered(call).await));

    // The server is known each time, but there is no signature.
    let expected = "06\n05\n1\n06\n05\n1\nThe agent has no identities.\n";
    assert_eq!(output, expected);
    let (kind, fingerprint) = shown(host.public_key().key_data());
    let unlisted = format!("deploy on a server that is not in the list ({kind} {fingerprint})");
    let expected = format!("SSH refused: deploy@example.com ({DAMAGED}), {unlisted}");
    assert_eq!(after, [expected]);
    let expected = json!([
        { "login": "deploy@example.com", "refused": DAMAGED },
        { "login": null, "refused": unlisted },
    ]);
    assert_eq!(chat.uses().await, expected);
}

#[tokio::test]
async fn the_agent_is_told_where_it_can_log_in() {
    let chat = Chat::with_commands().await;
    let (app, id) = (&chat.app, &chat.agent_id);
    let told = || {
        let agents = fs::read_to_string(chat.work("agents.json")).unwrap();
        let agents: Value = serde_json::from_str(&agents).unwrap();
        let prompt = agents["webmaster"]["prompt"].as_str().unwrap();
        prompt.contains("only works for these servers: git@github.com.")
    };
    chat.give_key().await;
    chat.say("ok").await;
    chat.ended().await;
    assert!(!told());

    let host_keys = vec![new_key("ed25519").public_key().clone()];
    let server = Login::parse("git@github.com").unwrap();
    ssh::save_server(app, id, server, host_keys).await.unwrap();
    chat.say("ok").await;
    chat.ended().await;
    assert!(told());

    // The one site of these is another one.
    for internet in [Internet::Sites, Internet::None] {
        chat.allow(internet, true).await;
        chat.say("ok").await;
        chat.ended().await;
        assert!(!told(), "{internet:?}");
    }
}
