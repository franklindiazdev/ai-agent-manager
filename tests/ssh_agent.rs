//! The SSH agent of a command, as the programs in the sandbox see it: over its socket.

mod common;

use std::future::ready;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ai_agent_manager::ssh::{
    Agent, Grant, Keeper, Login, MAX_USES, Server, Use, known_hosts, serve_agent, shown,
};
use base64::prelude::{BASE64_STANDARD, Engine};
use common::PATIENCE;
use common::ssh::{new_key, stored_key};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use sha2::{Digest, Sha256};
use signature::{Signer, Verifier};
use ssh_key::{HashAlg, PrivateKey, PublicKey, Signature};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;

const SESSION: [u8; 64] = [7; 64];
const OTHER_SESSION: [u8; 64] = [8; 64];
const LOGIN: &str = "deploy@example.com";
const HOSTBOUND: &str = "publickey-hostbound-v00@openssh.com";

const FAILURE: [u8; 1] = [5];
const SUCCESS: [u8; 1] = [6];

const NO_BIND: &str =
    "the program did not say which server it is, as OpenSSH does since version 8.9";
const NOT_PROVED: &str = "the server did not prove its key";
const FROM_ANOTHER_SERVER: &str = "the key cannot be used from another server";
const NOT_A_LOGIN: &str = "it was not a request for a login";
const NOT_LISTED: &str = "not in the list";
const NO_GRANT: &str = "the agent may not use its key any more";
const UNREADABLE: &str = "the app could not read its list of servers";

/// A key of a server and its signature over `SESSION` with SHA-1, made with OpenSSL.
const SHA1_KEY: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQCjbrTNpL0fkZgFhQ2YRsHSIS23BM+6ij7Ks2iZzOhT3C2lplYFiC1xftD5Oh/gMosLyrPNG8CduzU7mjnpQncwgxvcspRa3cGKHzojGZI+twfp9+P/BbsVB3Efs6YwL8fVSFi4WcYPWUZn2TnhdaTM8/Qu2tSvblEczUOwNY2NReF2cTKZP9PWlccTJmdWs3DUuVXjxWxaOvHJG2nyi2KDCHWecuX2kHVyBt3Jm+LB2qSvo3lDbNTYV9Qtp7Tx4prNcn+6gUbDTPcm2BdRiQwgVfgO+HtIY1ah/XFJuk5VNRiS/0fWl1oY4XVF2VwK2qkgeFuDMNxX9dLBOP8tZJnD";
const SHA1_SIGNATURE: &str = "T4AWmHDsKRS6D+6Qs6sp/fhX+AAb+z7HcF8Wg5GLxz5UXgbVP6AN43B5a3kZxgsCMOMcN+I2xqJHaAmEtFFjbApYGUM+oGrfn1ktehiy2BwcaPBeUBeacrGm/bhYQ/NArLFxGmwz2o0MgPr62w5V29fXvxaNMzRUmzL9tIq+eus2Nazfwg9W0klD/MSxE15SE51YNjf7Hy4qTfe4/+aiBSTJc3ab15V7gEu+y1hHy4/G8ocaPZLqGTkyK/OCtkViwdmO2Ikkj+nZ8zxBYuRfgaFULvLzW1QvopkaCxa3dcD8NhQOfbDm3ceYXs4ypyg6SqGgF5lUATDUkCkOZx7tBw==";

/// Stands for the database and the TPM. A test can change what they say.
#[derive(Clone)]
struct TestKeeper(Arc<World>);

struct World {
    key: PrivateKey,
    grant: Mutex<Option<Grant>>,
    /// Whether nobody can say what the grant is.
    is_broken: AtomicBool,
    /// Why there is no signature.
    problem: Mutex<Option<&'static str>>,
    /// What happens while the next signature is made.
    meanwhile: Mutex<Option<Meanwhile>>,
    signed: AtomicUsize,
}

type Meanwhile = Box<dyn FnOnce(&World) + Send>;

impl Keeper for TestKeeper {
    fn grant(&self) -> BoxFuture<'_, anyhow::Result<Option<Grant>>> {
        let grant = self.0.grant.lock().unwrap().clone();
        ready(match self.0.is_broken.load(Ordering::Relaxed) {
            true => Err(anyhow::anyhow!("the disk is gone")),
            false => Ok(grant),
        })
        .boxed()
    }

    fn sign<'a>(
        &'a self,
        grant: &'a Grant,
        data: &'a [u8],
    ) -> BoxFuture<'a, Result<Signature, String>> {
        assert_eq!(&grant.key.public, self.0.key.public_key());
        let problem = *self.0.problem.lock().unwrap();
        if let Some(meanwhile) = self.0.meanwhile.lock().unwrap().take() {
            meanwhile(&self.0);
        }
        ready(match problem {
            Some(problem) => Err(problem.to_owned()),
            None => {
                self.0.signed.fetch_add(1, Ordering::Relaxed);
                Ok(self.0.key.try_sign(data).unwrap())
            }
        })
        .boxed()
    }
}

/// The agent of one command, with its socket.
struct Served {
    keeper: TestKeeper,
    agent: Arc<Agent>,
    socket: PathBuf,
    _tmp: TempDir,
}

/// Serves an agent with the key `own` that may log in as `LOGIN` to a server with these
/// keys.
fn serve(own: &PrivateKey, host_keys: &[&PublicKey]) -> Served {
    serve_all(own, &[(LOGIN, host_keys)])
}

/// `serve`, for several servers with their logins and keys.
fn serve_all(own: &PrivateKey, servers: &[(&str, &[&PublicKey])]) -> Served {
    let servers = servers.iter().map(|(login, host_keys)| Server {
        id: (*login).to_owned(),
        login: Login::parse(login).unwrap(),
        host_keys: host_keys.iter().map(|key| (*key).clone()).collect(),
    });
    let servers: Vec<Server> = servers.collect();
    let grant = Grant {
        key: stored_key(own.public_key()),
        servers: servers.clone(),
    };
    let keeper = TestKeeper(Arc::new(World {
        key: own.clone(),
        grant: Mutex::new(Some(grant)),
        is_broken: AtomicBool::new(false),
        problem: Mutex::default(),
        meanwhile: Mutex::default(),
        signed: AtomicUsize::new(0),
    }));
    let agent = Arc::new(Agent::new(keeper.clone(), &servers));
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("ssh-agent.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    tokio::spawn(serve_agent(listener, agent.clone()));
    Served {
        keeper,
        agent,
        socket,
        _tmp: tmp,
    }
}

impl Served {
    async fn connect(&self) -> Client {
        Client(UnixStream::connect(&self.socket).await.unwrap())
    }

    /// A connection to the server `host`, as `ssh` has it before it asks for a login.
    async fn connect_bound(&self, host: &PrivateKey) -> Client {
        let mut client = self.connect().await;
        assert_eq!(client.ask(&bind(host, &SESSION)).await, SUCCESS);
        client
    }

    fn change_grant(&self, change: impl FnOnce(&mut Option<Grant>)) {
        change(&mut self.keeper.0.grant.lock().unwrap());
    }

    fn set_problem(&self, problem: Option<&'static str>) {
        *self.keeper.0.problem.lock().unwrap() = problem;
    }
}

/// A program in the sandbox.
struct Client(UnixStream);

impl Client {
    async fn send(&mut self, message: &[u8]) {
        self.0.write_all(&string(message)).await.unwrap();
    }

    async fn answer(&mut self) -> Vec<u8> {
        let length = timeout(PATIENCE, self.0.read_u32()).await;
        let mut answer = vec![0; length.expect("no answer").unwrap() as usize];
        self.0.read_exact(&mut answer).await.unwrap();
        answer
    }

    async fn ask(&mut self, message: &[u8]) -> Vec<u8> {
        self.send(message).await;
        self.answer().await
    }

    async fn is_closed(&mut self) -> bool {
        let read = timeout(PATIENCE, self.0.read_u8()).await;
        read.expect("the connection stays open").is_err()
    }
}

/// The bytes with their length before them, as SSH writes them.
fn string(bytes: &[u8]) -> Vec<u8> {
    let length = u32::try_from(bytes.len()).unwrap();
    [&length.to_be_bytes(), bytes].concat()
}

fn blob(key: &PublicKey) -> Vec<u8> {
    key.to_bytes().unwrap()
}

/// What `ssh` says about the server once it is connected.
fn bind(host: &PrivateKey, session: &[u8]) -> Vec<u8> {
    bind_of(host.public_key(), session, &host.try_sign(session).unwrap())
}

fn bind_of(host_key: &PublicKey, session: &[u8], signature: &Signature) -> Vec<u8> {
    let signature = Vec::try_from(signature.clone()).unwrap();
    raw_bind(&blob(host_key), session, &signature, 0)
}

fn raw_bind(host_key: &[u8], session: &[u8], signature: &[u8], forwarding: u8) -> Vec<u8> {
    [
        &[27][..],
        &string(b"session-bind@openssh.com"),
        &string(host_key),
        &string(session),
        &string(signature),
        &[forwarding],
    ]
    .concat()
}

/// A request for a login in its parts, so that a test can change one of them.
#[derive(Clone)]
struct Request {
    key: Vec<u8>,
    session: Vec<u8>,
    kind: u8,
    user: Vec<u8>,
    service: &'static str,
    method: &'static str,
    has_signature: u8,
    algorithm: &'static str,
    key_in_data: Vec<u8>,
    host_key: Option<Vec<u8>>,
    after_data: Vec<u8>,
    flags: Vec<u8>,
}

impl Request {
    /// As `ssh` makes it since version 8.9.
    fn new(own: &PrivateKey, host: &PublicKey, user: &str) -> Request {
        Request {
            key: blob(own.public_key()),
            session: SESSION.to_vec(),
            kind: 50,
            user: user.into(),
            service: "ssh-connection",
            method: HOSTBOUND,
            has_signature: 1,
            algorithm: "ecdsa-sha2-nistp256",
            key_in_data: blob(own.public_key()),
            host_key: Some(blob(host)),
            after_data: Vec::new(),
            flags: vec![0; 4],
        }
    }

    fn with(&self, change: impl FnOnce(&mut Request)) -> Request {
        let mut changed = self.clone();
        change(&mut changed);
        changed
    }

    fn data(&self) -> Vec<u8> {
        [
            string(&self.session),
            vec![self.kind],
            string(&self.user),
            string(self.service.as_bytes()),
            string(self.method.as_bytes()),
            vec![self.has_signature],
            string(self.algorithm.as_bytes()),
            string(&self.key_in_data),
            self.host_key.as_deref().map(string).unwrap_or_default(),
            self.after_data.clone(),
        ]
        .concat()
    }

    fn message(&self) -> Vec<u8> {
        self.message_with(&self.data())
    }

    fn message_with(&self, data: &[u8]) -> Vec<u8> {
        [&[13][..], &string(&self.key), &string(data), &self.flags].concat()
    }
}

/// The signature in an answer. It has to be all that is there.
#[track_caller]
fn signature_in(answer: &[u8]) -> Signature {
    assert_eq!(answer[0], 14, "{answer:?}");
    let signature = &answer[5..];
    assert_eq!(answer[1..], string(signature));
    Signature::try_from(signature).unwrap()
}

fn worked(login: &str) -> Use {
    Use {
        login: Some(login.to_owned()),
        refused: None,
    }
}

fn refused(login: Option<&str>, reason: &str) -> Use {
    Use {
        login: login.map(str::to_owned),
        refused: Some(reason.to_owned()),
    }
}

/// How a refusal names a server that is not listed.
fn unlisted(user: &str, host: &PublicKey) -> String {
    let (kind, fingerprint) = shown(host.key_data());
    format!("{user} on a server that is not in the list ({kind} {fingerprint})")
}

#[tokio::test]
async fn a_login_to_a_listed_server_is_signed() {
    let own = new_key("ecdsa");
    let rsa = new_key("rsa");
    let rsa_signs = |hash, data: &[u8]| {
        let pair = rsa.key_data().rsa().unwrap();
        (pair, Some(hash)).try_sign(data).unwrap()
    };
    type Sign<'a> = Box<dyn Fn(&[u8]) -> Signature + 'a>;
    let mut hosts: Vec<(&str, PublicKey, Sign)> = vec![
        (
            "rsa-sha2-256",
            rsa.public_key().clone(),
            Box::new(|data| rsa_signs(HashAlg::Sha256, data)),
        ),
        (
            "rsa-sha2-512",
            rsa.public_key().clone(),
            Box::new(|data| rsa_signs(HashAlg::Sha512, data)),
        ),
    ];
    for kind in [
        "ssh-ed25519",
        "ecdsa-sha2-nistp256",
        "ecdsa-sha2-nistp384",
        "ecdsa-sha2-nistp521",
    ] {
        let host = new_key(kind);
        let public = host.public_key().clone();
        let sign = move |data: &[u8]| host.try_sign(data).unwrap();
        hosts.push((kind, public, Box::new(sign)));
    }

    for (kind, host, sign) in hosts {
        let signature = sign(&SESSION);
        assert_eq!(signature.algorithm().as_str(), kind);
        let good_bind = bind_of(&host, &SESSION, &signature);
        for method in ["publickey", HOSTBOUND] {
            let served = serve(&own, &[&host]);
            let mut client = served.connect().await;
            assert_eq!(client.ask(&good_bind).await, SUCCESS, "{kind}");
            let request = Request::new(&own, &host, "deploy").with(|r| {
                r.method = method;
                r.host_key = (method == HOSTBOUND).then(|| blob(&host));
            });
            let signature = signature_in(&client.ask(&request.message()).await);
            assert_eq!(signature.algorithm().as_str(), "ecdsa-sha2-nistp256");
            let public = own.public_key().key_data();
            public.verify(&request.data(), &signature).unwrap();
            assert_eq!(served.agent.uses(), [worked(LOGIN)], "{kind} {method}");
        }

        // The same signature proves nothing about another session.
        let served = serve(&own, &[&host]);
        let mut client = served.connect().await;
        let stolen = bind_of(&host, &OTHER_SESSION, &signature);
        assert_eq!(client.ask(&stolen).await, FAILURE, "{kind}");
        let request = Request::new(&own, &host, "deploy").with(|r| {
            r.session = OTHER_SESSION.to_vec();
        });
        assert_eq!(client.ask(&request.message()).await, FAILURE, "{kind}");
        assert_eq!(served.agent.uses(), [refused(None, NOT_PROVED)], "{kind}");
    }
}

#[tokio::test]
async fn a_user_and_a_host_key_belong_to_the_same_server() {
    let own = new_key("ecdsa");
    let (shop, shop_first) = (new_key("ed25519"), new_key("ecdsa"));
    let (mail, mail_first) = (new_key("ed25519"), new_key("ecdsa"));
    let servers: [(&str, &[&PublicKey]); 2] = [
        (
            "deploy@shop.example",
            &[shop_first.public_key(), shop.public_key()],
        ),
        (
            "root@mail.example",
            &[mail_first.public_key(), mail.public_key()],
        ),
    ];

    // Each with the second key of its server.
    for (host, user, login, other_user, other_login) in [
        (
            &shop,
            "deploy",
            "deploy@shop.example",
            "root",
            "root@shop.example",
        ),
        (
            &mail,
            "root",
            "root@mail.example",
            "deploy",
            "deploy@mail.example",
        ),
    ] {
        let served = serve_all(&own, &servers);
        let mut client = served.connect_bound(host).await;
        let request = Request::new(&own, host.public_key(), user);
        let signature = signature_in(&client.ask(&request.message()).await);
        let public = own.public_key().key_data();
        public.verify(&request.data(), &signature).unwrap();
        assert_eq!(served.agent.uses(), [worked(login)]);

        let request = Request::new(&own, host.public_key(), other_user);
        let answer = client.ask(&request.message()).await;
        assert_eq!(answer, FAILURE, "{other_login}");
        let expected = [worked(login), refused(Some(other_login), NOT_LISTED)];
        assert_eq!(served.agent.uses(), expected);
    }
}

#[tokio::test]
async fn everything_else_is_refused() {
    let own = new_key("ecdsa");
    let host = new_key("ed25519");
    let host_key = host.public_key();
    let other = new_key("ed25519");
    let good_bind = bind(&host, &SESSION);
    let good = Request::new(&own, host_key, "deploy");
    let host_signature = Vec::try_from(host.try_sign(&SESSION).unwrap()).unwrap();

    let sha1_key = PublicKey::from_openssh(SHA1_KEY).unwrap();
    let sha1_signature = BASE64_STANDARD.decode(SHA1_SIGNATURE).unwrap();
    let sha1_signature = [string(b"ssh-rsa"), string(&sha1_signature)].concat();
    // A key in a security stick, whose signature is right.
    let stick = [
        string(b"sk-ssh-ed25519@openssh.com"),
        string(host_key.key_data().ed25519().unwrap().as_ref()),
        string(b"ssh:"),
    ]
    .concat();
    let touched_once = [1, 0, 0, 0, 1];
    let hash = |bytes: &[u8]| Sha256::digest(bytes).to_vec();
    let by_stick = [&hash(b"ssh:")[..], &touched_once, &hash(&SESSION)].concat();
    let stick_signature = [
        &string(b"sk-ssh-ed25519@openssh.com")[..],
        &string(host.try_sign(&by_stick).unwrap().as_bytes()),
        &touched_once,
    ]
    .concat();
    let stick_key = PublicKey::from_bytes(&stick).unwrap();
    stick_key
        .key_data()
        .verify(
            &SESSION,
            &Signature::try_from(&stick_signature[..]).unwrap(),
        )
        .unwrap();
    // The same key as in the list, but with the name of a signature for its type.
    let rsa = new_key("rsa");
    let usual = blob(rsa.public_key());
    let renamed = [&string(b"rsa-sha2-512"), &usual[4 + b"ssh-rsa".len()..]].concat();
    let rsa_signature = Vec::try_from(rsa.try_sign(&SESSION).unwrap()).unwrap();
    let by_renamed = raw_bind(&renamed, &SESSION, &rsa_signature, 0);
    let unknown = [string(b"ssh-new@example.com"), string(b"key")].concat();
    let unknown_key = PublicKey::from_bytes(&unknown).unwrap();
    let listed = [
        host_key,
        rsa.public_key(),
        &sha1_key,
        &stick_key,
        &unknown_key,
    ];

    let forwarded = raw_bind(&blob(host_key), &SESSION, &host_signature, 1);
    let badly_forwarded = raw_bind(&blob(host_key), &SESSION, b"", 1);
    let by_other = bind_of(host_key, &SESSION, &other.try_sign(&SESSION).unwrap());
    let other_session = bind_of(host_key, &SESSION, &host.try_sign(&OTHER_SESSION).unwrap());
    let sha1 = raw_bind(&blob(&sha1_key), &SESSION, &sha1_signature, 0);
    let by_stick = raw_bind(&stick, &SESSION, &stick_signature, 0);
    let by_unknown = raw_bind(&unknown, &SESSION, &host_signature, 0);
    let longer = [&good_bind[..], &[0]].concat();
    let shorter = good_bind[..good_bind.len() - 1].to_vec();
    // Each bind with its answer. After them comes a good request.
    type Binds<'a> = &'a [(&'a [u8], u8)];
    let binds: &[(&str, Binds, &str)] = &[
        ("no bind", &[], NO_BIND),
        ("signed by another key", &[(&by_other, 5)], NOT_PROVED),
        ("another session", &[(&other_session, 5)], NOT_PROVED),
        ("SHA-1", &[(&sha1, 5)], NOT_PROVED),
        ("a security stick", &[(&by_stick, 5)], NOT_PROVED),
        ("an unknown type", &[(&by_unknown, 5)], NOT_PROVED),
        ("an odd type", &[(&by_renamed, 5)], NOT_PROVED),
        ("a longer bind", &[(&longer, 5)], NOT_PROVED),
        ("a shorter bind", &[(&shorter, 5)], NOT_PROVED),
        // What the other end of `ssh -A` can send.
        (
            "a good bind after a refused one",
            &[(&by_other, 5), (&good_bind, 5)],
            NOT_PROVED,
        ),
        (
            "a good bind after a forwarded one",
            &[(&forwarded, 5), (&good_bind, 5)],
            FROM_ANOTHER_SERVER,
        ),
        (
            "a forwarded bind without a signature",
            &[(&badly_forwarded, 5), (&good_bind, 5)],
            FROM_ANOTHER_SERVER,
        ),
        (
            "a second bind",
            &[(&good_bind, 6), (&good_bind, 5)],
            FROM_ANOTHER_SERVER,
        ),
        (
            "a forwarded bind after a good one",
            &[(&good_bind, 6), (&forwarded, 5)],
            FROM_ANOTHER_SERVER,
        ),
    ];
    for (name, binds, reason) in binds {
        let served = serve(&own, &listed);
        let mut client = served.connect().await;
        for (bind, answer) in *binds {
            assert_eq!(client.ask(bind).await, [*answer], "{name}");
        }
        // A refused bind is seen without any request.
        if binds.iter().any(|(_, answer)| *answer == 5) {
            assert_eq!(served.agent.uses(), [refused(None, reason)], "{name}");
        }
        assert_eq!(client.ask(&good.message()).await, FAILURE, "{name}");
        assert_eq!(served.agent.uses(), [refused(None, reason)], "{name}");
        // Another connection is not touched by that.
        let mut client = served.connect_bound(&host).await;
        signature_in(&client.ask(&good.message()).await);
    }

    type Change = Box<dyn FnOnce(&mut Request)>;
    let other_key = blob(new_key("ecdsa").public_key());
    let (key, key_in_data) = (other_key.clone(), other_key);
    let other_host = blob(other.public_key());
    let requests: Vec<(&str, Change)> = vec![
        (
            "another session",
            Box::new(|r| r.session = OTHER_SESSION.to_vec()),
        ),
        ("type 51", Box::new(|r| r.kind = 51)),
        ("another service", Box::new(|r| r.service = "sshd")),
        (
            "another method",
            Box::new(|r| {
                r.method = "password";
                // Otherwise it would only be too long.
                r.host_key = None;
            }),
        ),
        ("no signature flag", Box::new(|r| r.has_signature = 0)),
        ("an odd signature flag", Box::new(|r| r.has_signature = 2)),
        (
            "another algorithm",
            Box::new(|r| r.algorithm = "ssh-ed25519"),
        ),
        (
            "another key in the data",
            Box::new(|r| r.key_in_data = key_in_data),
        ),
        ("another key in the request", Box::new(|r| r.key = key)),
        ("a longer data", Box::new(|r| r.after_data = vec![0])),
        ("a longer request", Box::new(|r| r.flags = vec![0; 5])),
        ("a request without flags", Box::new(|r| r.flags.clear())),
        (
            "another host key",
            Box::new(|r| r.host_key = Some(other_host)),
        ),
        ("no host key", Box::new(|r| r.host_key = None)),
        (
            "a host key in the usual method",
            Box::new(|r| r.method = "publickey"),
        ),
        ("a long user", Box::new(|r| r.user = vec![b'a'; 257])),
    ];
    let mut messages: Vec<(&str, Vec<u8>)> = requests
        .into_iter()
        .map(|(name, change)| (name, good.with(change).message()))
        .collect();
    let data = good.data();
    messages.push(("no data", good.message_with(b"")));
    messages.push(("a shorter data", good.message_with(&data[..data.len() - 1])));
    messages.push(("something else", good.message_with(b"SSHSIG and a file")));
    messages.push(("nothing", vec![13]));
    for (name, message) in messages {
        let served = serve(&own, &listed);
        let mut client = served.connect_bound(&host).await;
        assert_eq!(client.ask(&message).await, FAILURE, "{name}");
        assert_eq!(served.agent.uses(), [refused(None, NOT_A_LOGIN)], "{name}");
    }

    let long = "a".repeat(256);
    let long_login = format!("{long}@example.com");
    for (host, user, login, reason) in [
        (&host, "root", Some("root@example.com"), NOT_LISTED),
        (&host, "Deploy", Some("Deploy@example.com"), NOT_LISTED),
        (&host, "a b", Some("\"a b\"@example.com"), NOT_LISTED),
        (&host, "", Some("\"\"@example.com"), NOT_LISTED),
        (&host, &long, Some(&long_login), NOT_LISTED),
        (&other, "root", None, &unlisted("root", other.public_key())),
        (
            &other,
            "a\nb",
            None,
            &unlisted("\"a\\nb\"", other.public_key()),
        ),
    ] {
        let served = serve(&own, &listed);
        let mut client = served.connect_bound(host).await;
        let request = Request::new(&own, host.public_key(), user);
        assert_eq!(client.ask(&request.message()).await, FAILURE, "{user}");
        assert_eq!(served.agent.uses(), [refused(login, reason)], "{user}");
    }

    let served = serve(&own, &listed);
    served.change_grant(|grant| *grant = None);
    let mut client = served.connect_bound(&host).await;
    assert_eq!(client.ask(&good.message()).await, FAILURE);
    assert_eq!(served.agent.uses(), [refused(None, NO_GRANT)]);

    let served = serve(&own, &listed);
    served.keeper.0.is_broken.store(true, Ordering::Relaxed);
    let mut client = served.connect_bound(&host).await;
    assert_eq!(client.ask(&[11]).await, FAILURE);
    assert_eq!(client.ask(&good.message()).await, FAILURE);
    assert_eq!(served.agent.uses(), [refused(None, UNREADABLE)]);

    let served = serve(&own, &listed);
    served.set_problem(Some("The TPM is gone."));
    let mut client = served.connect_bound(&host).await;
    assert_eq!(client.ask(&good.message()).await, FAILURE);
    let expected = [refused(Some(LOGIN), "The TPM is gone.")];
    assert_eq!(served.agent.uses(), expected);
}

#[tokio::test]
async fn the_list_has_the_one_key() {
    let mut own = new_key("ecdsa");
    own.set_comment("backup-bot@ai-agent-manager");
    let host = new_key("ed25519");
    let served = serve(&own, &[host.public_key()]);
    let mut client = served.connect().await;

    let one = [
        &[12, 0, 0, 0, 1][..],
        &string(&blob(own.public_key())),
        &string(b"backup-bot@ai-agent-manager"),
    ]
    .concat();
    assert_eq!(client.ask(&[11]).await, one);
    let kept = served.keeper.0.grant.lock().unwrap().take();
    assert_eq!(client.ask(&[11]).await, [12, 0, 0, 0, 0]);
    served.change_grant(|grant| *grant = kept);
    assert_eq!(client.ask(&[11]).await, one);
    // Looking is no use of the key.
    assert_eq!(served.agent.uses(), []);
}

#[tokio::test]
async fn a_change_counts_at_once() {
    let own = new_key("ecdsa");
    let host = new_key("ed25519");
    let served = serve(&own, &[host.public_key()]);
    let mut client = served.connect_bound(&host).await;
    let request = Request::new(&own, host.public_key(), "deploy").message();
    signature_in(&client.ask(&request).await);

    let mut servers = Vec::new();
    served.change_grant(|grant| {
        servers = std::mem::take(&mut grant.as_mut().unwrap().servers);
    });
    assert_eq!(client.ask(&request).await, FAILURE);
    let not_listed = refused(None, &unlisted("deploy", host.public_key()));
    assert_eq!(served.agent.uses(), [worked(LOGIN), not_listed.clone()]);

    served.change_grant(|grant| grant.as_mut().unwrap().servers = servers);
    signature_in(&client.ask(&request).await);
    served.change_grant(|grant| *grant = None);
    assert_eq!(client.ask(&request).await, FAILURE);
    let expected = [worked(LOGIN), not_listed, refused(None, NO_GRANT)];
    assert_eq!(served.agent.uses(), expected);
}

/// The TPM can take long. What the operator takes away in that time counts, too.
#[tokio::test]
async fn a_change_counts_while_a_signature_is_made() {
    let own = new_key("ecdsa");
    let host = new_key("ed25519");
    let request = Request::new(&own, host.public_key(), "deploy").message();
    let other_key = stored_key(new_key("ecdsa").public_key());
    let unlisted = unlisted("deploy", host.public_key());
    let changes: Vec<(&str, Meanwhile, &str)> = vec![
        (
            "the server is removed",
            Box::new(|world| {
                world
                    .grant
                    .lock()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .servers
                    .clear()
            }),
            &unlisted,
        ),
        (
            "the key is deleted",
            Box::new(|world| *world.grant.lock().unwrap() = None),
            NO_GRANT,
        ),
        (
            "there is another key",
            Box::new(|world| world.grant.lock().unwrap().as_mut().unwrap().key = other_key),
            NOT_A_LOGIN,
        ),
        (
            "nobody can say what holds",
            Box::new(|world| world.is_broken.store(true, Ordering::Relaxed)),
            UNREADABLE,
        ),
    ];
    for (name, change, reason) in changes {
        let served = serve(&own, &[host.public_key()]);
        let mut client = served.connect_bound(&host).await;
        *served.keeper.0.meanwhile.lock().unwrap() = Some(change);

        assert_eq!(client.ask(&request).await, FAILURE, "{name}");

        assert_eq!(served.keeper.0.signed.load(Ordering::Relaxed), 1, "{name}");
        assert_eq!(served.agent.uses(), [refused(None, reason)], "{name}");
    }
}

#[tokio::test]
async fn other_messages_are_refused() {
    let own = new_key("ecdsa");
    let host = new_key("ed25519");
    let served = serve(&own, &[host.public_key()]);
    let mut client = served.connect_bound(&host).await;

    assert_eq!(client.ask(&[]).await, FAILURE);
    // To add, to remove and to lock keys, and what is not in the protocol.
    for kind in (17..=26).chain([0, 1, 12, 255]) {
        let message = [&[kind][..], &string(&blob(own.public_key()))].concat();
        assert_eq!(client.ask(&message).await, FAILURE, "{kind}");
    }
    let query = [&[27][..], &string(b"query")].concat();
    assert_eq!(client.ask(&query).await, [28]);
    assert_eq!(client.ask(&[27]).await, [28]);
    assert_eq!(served.agent.uses(), []);
    // None of them did anything to the connection.
    let request = Request::new(&own, host.public_key(), "deploy");
    signature_in(&client.ask(&request.message()).await);
}

#[tokio::test]
async fn limits_hold() {
    let own = new_key("ecdsa");
    let host = new_key("ed25519");
    let served = serve(&own, &[host.public_key()]);

    let mut client = served.connect().await;
    assert_eq!(client.ask(&vec![0; 256 * 1024]).await, FAILURE);
    for length in [256 * 1024 + 1, u32::MAX] {
        let mut client = served.connect().await;
        client.0.write_u32(length).await.unwrap();
        assert!(client.is_closed().await, "{length}");
    }
    drop(client);

    // Refused requests count as well, and so do those of other connections.
    let request = Request::new(&own, host.public_key(), "deploy").message();
    let mut first = served.connect().await;
    let mut second = served.connect_bound(&host).await;
    for _ in 0..50 {
        assert_eq!(first.ask(&request).await, FAILURE);
        signature_in(&second.ask(&request).await);
    }
    assert_eq!(second.ask(&request).await, FAILURE);
    assert_eq!(served.keeper.0.signed.load(Ordering::Relaxed), 50);
    let expected = [
        refused(None, NO_BIND),
        worked(LOGIN),
        refused(None, "more than 100 requests in one command"),
    ];
    assert_eq!(served.agent.uses(), expected);

    let mut third = served.connect().await;
    let mut fourth = served.connect().await;
    for client in [&mut first, &mut second, &mut third, &mut fourth] {
        assert_eq!(client.ask(&[0]).await, FAILURE);
    }
    let mut fifth = served.connect().await;
    fifth.send(&[0]).await;
    let early = timeout(Duration::from_millis(300), fifth.answer()).await;
    assert!(early.is_err(), "{early:?}");
    drop(third);
    assert_eq!(fifth.answer().await, FAILURE);
}

/// Each of them reads the database.
#[tokio::test]
async fn the_list_is_given_1000_times() {
    let own = new_key("ecdsa");
    let host = new_key("ed25519");
    let served = serve(&own, &[host.public_key()]);
    let mut first = served.connect().await;
    let mut second = served.connect_bound(&host).await;

    // Those of other connections count as well.
    for _ in 0..500 {
        for client in [&mut first, &mut second] {
            assert_eq!(client.ask(&[11]).await[0], 12);
        }
    }
    assert_eq!(served.agent.uses(), []);
    for client in [&mut first, &mut second] {
        assert_eq!(client.ask(&[11]).await, FAILURE);
    }
    let too_many = || refused(None, "more than 1000 list requests in one command");
    assert_eq!(served.agent.uses(), [too_many()]);

    // They take nothing from the signatures.
    let request = Request::new(&own, host.public_key(), "deploy").message();
    for _ in 0..100 {
        signature_in(&second.ask(&request).await);
    }
    assert_eq!(second.ask(&request).await, FAILURE);
    let expected = [
        too_many(),
        worked(LOGIN),
        refused(None, "more than 100 requests in one command"),
    ];
    assert_eq!(served.agent.uses(), expected);
}

#[tokio::test]
async fn uses_are_kept_once_and_up_to_20() {
    let own = new_key("ecdsa");
    let host = new_key("ed25519");
    let served = serve(&own, &[host.public_key()]);
    let mut client = served.connect_bound(&host).await;
    let request = |user: &str| Request::new(&own, host.public_key(), user).message();
    let not_listed = |user: &str| refused(Some(&format!("{user}@example.com")), NOT_LISTED);

    served.set_problem(Some("The TPM is gone."));
    let gone = refused(Some(LOGIN), "The TPM is gone.");
    for user in ["deploy", "root", "deploy", "root"] {
        assert_eq!(client.ask(&request(user)).await, FAILURE);
    }
    assert_eq!(served.agent.uses(), [gone, not_listed("root")]);
    served.set_problem(None);
    for _ in 0..2 {
        signature_in(&client.ask(&request("deploy")).await);
        assert_eq!(served.agent.uses(), [worked(LOGIN), not_listed("root")]);
    }

    let served = serve(&own, &[host.public_key()]);
    let mut client = served.connect_bound(&host).await;
    for i in 0..25 {
        let answer = client.ask(&request(&format!("me{i}"))).await;
        assert_eq!(answer, FAILURE);
    }
    let mut expected: Vec<Use> = (0..MAX_USES)
        .map(|i| not_listed(&format!("me{i}")))
        .collect();
    assert_eq!(expected.len(), 20);
    assert_eq!(served.agent.uses(), expected);
    signature_in(&client.ask(&request("deploy")).await);
    expected[MAX_USES - 1] = worked(LOGIN);
    assert_eq!(served.agent.uses(), expected);
}

/// Somebody else can still have a connection of the command at that moment.
#[tokio::test]
async fn nothing_is_signed_once_the_command_is_over() {
    let own = new_key("ecdsa");
    let host = new_key("ed25519");
    let served = serve(&own, &[host.public_key()]);
    let mut client = served.connect_bound(&host).await;
    let request = Request::new(&own, host.public_key(), "deploy").message();
    signature_in(&client.ask(&request).await);

    assert_eq!(served.agent.close(), [worked(LOGIN)]);

    assert_eq!(client.ask(&request).await, FAILURE);
    assert_eq!(served.agent.close(), []);
}

#[tokio::test]
async fn an_agent_knows_the_text_for_known_hosts() {
    let host = new_key("ed25519");
    let served = serve(&new_key("ecdsa"), &[host.public_key()]);
    let servers = served
        .keeper
        .0
        .grant
        .lock()
        .unwrap()
        .clone()
        .unwrap()
        .servers;
    assert!(
        served
            .agent
            .known_hosts()
            .starts_with("example.com ssh-ed25519 ")
    );
    assert_eq!(served.agent.known_hosts(), known_hosts(&servers));
}
