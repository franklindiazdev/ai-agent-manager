//! What the tests of pages need: servers on this computer, the program that reads a page,
//! and the proxy of the app.

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use ai_agent_manager::access::Site;
use ai_agent_manager::pages::{Address, Reader, Request, check_address};
use ai_agent_manager::sandbox::{Gate, PROXY_SOCKET, Reach, serve_proxy};
use tempfile::TempDir;
use tokio::io::copy_bidirectional;
use tokio::net::{UnixListener, UnixStream};

use super::PATIENCE;

pub const ALMOST_NO_TEXT: &str =
    "This page has almost no text. It may be built by JavaScript: try browser=true.";

/// A server on this computer that answers with what `answer` gives for a path, and
/// then closes the connection. It keeps the heads of all requests.
///
/// The names in these tests end with `.localhost`. If a rule were missing, a
/// connection to one of them would still not leave this computer.
pub struct Server {
    pub port: u16,
    pub heads: Arc<Mutex<Vec<String>>>,
}

impl Server {
    pub fn start(answer: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> Server {
        Server::with_streams(move |path, stream| {
            // The reader may have left, because it had enough.
            let _ = stream.write_all(&answer(path));
        })
    }

    pub fn with_streams(serve: impl Fn(&str, &mut TcpStream) + Send + Sync + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(Mutex::new(Vec::new()));
        let (serve, seen) = (Arc::new(serve), heads.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, serve, seen) = (stream.unwrap(), serve.clone(), seen.clone());
                thread::spawn(move || {
                    let head = read_head(&stream);
                    let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
                    seen.lock().unwrap().push(head);
                    serve(&path, &mut stream);
                });
            }
        });
        Server { port, heads }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    pub fn paths(&self) -> Vec<String> {
        let heads = self.heads.lock().unwrap();
        let path = |head: &String| head.split(' ').nth(1).unwrap().to_owned();
        heads.iter().map(path).collect()
    }
}

pub fn read_head(stream: &TcpStream) -> String {
    let mut head = String::new();
    let mut reader = BufReader::new(stream);
    while !head.ends_with("\r\n\r\n") && reader.read_line(&mut head).unwrap_or(0) > 0 {}
    head
}

/// An answer with a type and, if it is not empty, more header lines.
pub fn answer(status: &str, headers: &str, body: impl AsRef<[u8]>) -> Vec<u8> {
    let body = body.as_ref();
    let length = body.len();
    let head = format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {length}\r\n\r\n");
    [head.as_bytes(), body].concat()
}

pub fn html(body: impl AsRef<[u8]>) -> Vec<u8> {
    answer("200 OK", "Content-Type: text/html\r\n", body)
}

pub fn moved(location: &str) -> Vec<u8> {
    answer("302 Found", &format!("Location: {location}\r\n"), "moved")
}

pub fn fixture(name: &str) -> Vec<u8> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pages");
    fs::read(fixtures.join(name)).unwrap()
}

pub fn text_fixture(name: &str) -> String {
    String::from_utf8(fixture(name)).unwrap()
}

pub fn request(url: impl Into<String>) -> Request {
    Request {
        url: url.into(),
        start: 0,
        obscura: None,
        chrome: None,
    }
}

/// Reads without a proxy, whatever the environment of the tests says.
pub fn reader(time_limit: Duration) -> Reader {
    Reader {
        proxy: None,
        home: std::env::temp_dir(),
        time_limit,
    }
}

pub fn read(url: impl Into<String>) -> String {
    reader(PATIENCE).read(&request(url)).unwrap()
}

pub fn problem(url: impl Into<String>) -> String {
    let error = reader(PATIENCE).read(&request(url)).unwrap_err();
    format!("{error:#}")
}

/// Reads a page that a server gives with these headers.
pub fn read_answer(headers: &'static str, body: impl Into<Vec<u8>>) -> String {
    let body = body.into();
    let server = Server::start(move |_| answer("200 OK", headers, &body));
    read(server.url("/page"))
}

/// The part before the text, and the text.
pub fn split(answer: &str) -> (&str, &str) {
    answer.split_once("\n\n").unwrap_or((answer, ""))
}

pub fn address(url: &str) -> Address {
    check_address(url).unwrap()
}

/// `ai-agent-manager page-read`, alone with a home of its own.
pub struct Program {
    pub tmp: TempDir,
    pub settings: Vec<(&'static str, String)>,
    /// So that a mistake cannot use up the memory of the computer.
    pub memory: u64,
}

impl Program {
    pub fn new() -> Program {
        Program {
            tmp: TempDir::new().unwrap(),
            settings: Vec::new(),
            memory: 4 << 30,
        }
    }

    pub fn with_proxy(port: u16, variable: &'static str) -> Program {
        let mut program = Program::new();
        let proxy = format!("http://127.0.0.1:{port}");
        program.settings.push((variable, proxy));
        program
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    pub fn run(&self, request: &str) -> Output {
        let file = self.file("request.json");
        fs::write(&file, request).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_ai-agent-manager"));
        command
            .arg("page-read")
            .arg(file)
            .env_clear()
            .env("HOME", self.tmp.path())
            .envs(self.settings.iter().map(|(name, value)| (name, value)));
        let limits = [
            (libc::RLIMIT_AS, self.memory),
            (libc::RLIMIT_CPU, 60),
            (libc::RLIMIT_CORE, 0),
        ];
        let limit = move || {
            for (resource, most) in limits {
                let limit = libc::rlimit {
                    rlim_cur: most,
                    rlim_max: most,
                };
                // SAFETY: the pointer is valid during the call.
                if unsafe { libc::setrlimit(resource, &limit) } == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        };
        // SAFETY: only makes system calls, which are allowed after a fork.
        unsafe { command.pre_exec(limit) };
        command.output().unwrap()
    }

    pub fn read(&self, url: &str) -> Output {
        self.run(&serde_json::to_string(&request(url)).unwrap())
    }

    /// The answer, which is all that the program says.
    pub fn answer(&self, url: &str) -> String {
        let output = self.read(url);
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success() && errors.is_empty(), "{errors}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// The one sentence that the program says instead of an answer.
    pub fn problem(&self, url: &str) -> String {
        sentence(self.read(url))
    }
}

/// What `read` gives. Again if it `was_late`, because on a very busy computer a limit of
/// time can end what takes far less otherwise. But what is always late stays so.
pub fn unless_late(read: impl Fn() -> Output, was_late: impl Fn(&Output) -> bool) -> Output {
    for _ in 0..2 {
        let output = read();
        if !was_late(&output) {
            return output;
        }
    }
    read()
}

pub fn sentence(output: Output) -> String {
    let errors = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{errors}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    let sentence = errors.strip_suffix('\n').unwrap().to_owned();
    assert!(!sentence.contains('\n') && !sentence.is_empty(), "{errors}");
    sentence
}

/// The proxy of the app with a gate that lets `sites` through. Every name leads to
/// `server`, except `nowhere.localhost`.
pub struct ProxyOfApp {
    pub port: u16,
    gate: Arc<Gate>,
    _tmp: TempDir,
}

impl ProxyOfApp {
    pub async fn start(sites: &[&str], server: u16) -> ProxyOfApp {
        let site = |host: &&str| Site {
            host: host.to_string(),
            port: None,
        };
        let lookup = move |host: &str, _| match host {
            "nowhere.localhost" => Vec::new(),
            _ => vec![(([127, 0, 0, 1], server).into(), true)],
        };
        let reach = Reach::Sites(sites.iter().map(site).collect());
        let gate = Arc::new(Gate::with_lookup(reach, Vec::new(), lookup));
        let tmp = TempDir::new().unwrap();
        let socket = tmp.path().join(PROXY_SOCKET);
        tokio::spawn(serve_proxy(
            UnixListener::bind(&socket).unwrap(),
            gate.clone(),
        ));

        // As in the sandbox, where programs can only be given a network address.
        let inside = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = inside.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut client, _)) = inside.accept().await {
                let mut proxy = UnixStream::connect(&socket).await.unwrap();
                tokio::spawn(async move { copy_bidirectional(&mut client, &mut proxy).await });
            }
        });
        ProxyOfApp {
            port,
            gate,
            _tmp: tmp,
        }
    }

    /// The targets that were asked for, with whether they were reached.
    pub fn visits(&self) -> Vec<(String, bool)> {
        let visits = self.gate.visits().into_iter();
        let mut visits: Vec<_> = visits.map(|v| (v.target, v.refused.is_none())).collect();
        visits.sort();
        visits
    }

    pub async fn read(&self, url: &'static str) -> String {
        let program = Program::with_proxy(self.port, "HTTP_PROXY");
        tokio::task::spawn_blocking(move || program.answer(url))
            .await
            .unwrap()
    }

    pub async fn problem(&self, url: &'static str) -> String {
        let program = Program::with_proxy(self.port, "HTTPS_PROXY");
        tokio::task::spawn_blocking(move || program.problem(url))
            .await
            .unwrap()
    }
}
