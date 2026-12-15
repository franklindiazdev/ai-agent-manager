//! The only way out of a sandbox: a proxy that opens tunnels and passes on plain
//! HTTP requests, to the places that its gate allows and to nothing else.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

use super::gate::{Gate, Reach, Target, number, shown};

const MAX_HEAD_BYTES: u64 = 8 * 1024;
const HEAD_TIME_LIMIT: Duration = Duration::from_secs(10);
const MAX_CONNECTIONS: usize = 64;

/// The header of an answer that is a refusal of this proxy. Without encryption, it
/// arrives in place of the answer of a site, and looks like one.
pub(crate) const REFUSAL_MARK: (&str, &str) = ("Proxy-Status", "ai-agent-manager");

/// Serves the sandbox that has `listener` in its channel folder. `gate` decides
/// where it may connect to. Dropping this ends the open connections too.
///
/// Connections over the limit wait until another one ends.
pub async fn serve_proxy(listener: UnixListener, gate: Arc<Gate>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => match accepted {
                Ok((client, _)) => {
                    connections.spawn(serve(client, gate.clone()));
                }
                Err(error) => {
                    eprintln!("cannot accept a proxy connection: {error}");
                    // Such as too many open files, which does not pass at once.
                    sleep(Duration::from_secs(1)).await;
                }
            },
            Some(_) = connections.join_next() => {}
        }
    }
}

async fn serve(client: UnixStream, gate: Arc<Gate>) {
    let mut client = BufReader::new(client);
    // Otherwise the client left, or was too slow.
    let Ok(Ok(head)) = timeout(HEAD_TIME_LIMIT, read_head(&mut client)).await else {
        return;
    };
    match &gate.reach {
        Reach::Exactly(targets) => serve_listed(client, &head, targets, &gate).await,
        Reach::Sites(_) | Reach::Public => serve_checked(client, &head, &gate).await,
    }
}

/// Opens tunnels to the targets on a list. For Claude Code.
async fn serve_listed(client: BufReader<UnixStream>, head: &[u8], targets: &[String], gate: &Gate) {
    let asked = asked_target(head);
    let listed = |target: &str| {
        targets
            .iter()
            .find(|entry| entry.eq_ignore_ascii_case(target))
    };
    let Some(target) = asked.and_then(listed) else {
        // It may be an agent that was fooled, or a new version of Claude Code.
        if gate.may_log() {
            let shown = shown(asked);
            eprintln!("a sandbox was refused a connection to {shown}");
        }
        return refuse(client, "403 Forbidden", "").await;
    };
    // The entry from the list, never the text of the request.
    match TcpStream::connect(target).await {
        Ok(server) => open_tunnel(client, server).await,
        Err(_) => refuse(client, "502 Bad Gateway", "").await,
    }
}

/// Serves tunnels and plain HTTP to what the rules of the gate allow.
async fn serve_checked(client: BufReader<UnixStream>, head: &[u8], gate: &Gate) {
    let Some(request) = Request::parse(head) else {
        let problem = "this request is too long or not understood.";
        return refuse(client, "400 Bad Request", problem).await;
    };
    let server = match gate.connect(request.target.as_ref()).await {
        Ok(server) => server,
        Err(refused) => return refuse(client, refused.status(), &refused.to_string()).await,
    };
    match request.message {
        None => open_tunnel(client, server).await,
        Some(message) => pass_on(client, server, message).await,
    }
}

/// Reads the head of a request, up to and with the empty line that ends it. It is
/// empty, and so refused, if it is too long.
async fn read_head(client: &mut BufReader<UnixStream>) -> io::Result<Vec<u8>> {
    // What follows the head stays in the reader.
    let mut limited = client.take(MAX_HEAD_BYTES);
    let mut head = Vec::new();
    limited.read_until(b'\n', &mut head).await?;
    let mut line = Vec::new();
    while line != b"\r\n" {
        line.clear();
        if limited.read_until(b'\n', &mut line).await? == 0 {
            return match limited.limit() {
                0 => Ok(Vec::new()),
                _ => Err(io::ErrorKind::UnexpectedEof.into()),
            };
        }
        head.extend(&line);
    }
    Ok(head)
}

/// The `host:port` that the first line of a request asks to be connected to.
fn asked_target(head: &[u8]) -> Option<&str> {
    let request_line = head.split_inclusive(|byte| *byte == b'\n').next()?;
    str::from_utf8(request_line)
        .ok()?
        .strip_prefix("CONNECT ")?
        .strip_suffix(" HTTP/1.1\r\n")
}

/// What a client asks for.
struct Request {
    /// `None` if the address is unusual.
    target: Option<Target>,
    /// What to send there. Without it, the client asks for a tunnel.
    message: Option<Message>,
}

/// A plain HTTP request, as the server gets it.
struct Message {
    head: Vec<u8>,
    body: Body,
}

/// How to find the end of what belongs to a request.
enum Body {
    Length(u64),
    Chunked,
}

impl Request {
    /// `None` if anything in it is unusual. The server could read it in another
    /// way than this.
    fn parse(head: &[u8]) -> Option<Request> {
        let lines = head.split_inclusive(|byte| *byte == b'\n');
        let mut lines = lines.map(|line| line.strip_suffix(b"\r\n"));
        let request_line = str::from_utf8(lines.next()??).ok()?;
        if request_line.contains(|c: char| c.is_ascii_control()) {
            return None;
        }
        let mut parts = request_line.split(' ');
        let (method, address, version) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() || !["HTTP/1.1", "HTTP/1.0"].contains(&version) {
            return None;
        }
        if method == "CONNECT" {
            return Some(Request {
                target: Target::parse(address, None),
                message: None,
            });
        }

        let is_method = |byte: u8| byte.is_ascii_uppercase() || byte == b'-';
        if method.is_empty() || !method.bytes().all(is_method) {
            return None;
        }
        let (scheme, address) = address.split_at_checked("http://".len())?;
        if !scheme.eq_ignore_ascii_case("http://") {
            return None;
        }
        let end = address.find(['/', '?']).unwrap_or(address.len());
        let (host, path) = address.split_at(end);
        let slash = if path.starts_with('/') { "" } else { "/" };
        let target = Target::parse(host, Some(80));

        let mut head = format!("{method} {slash}{path} {version}\r\n").into_bytes();
        // Never the one that the client sent, which can name another site.
        if let Some(target) = &target {
            head.extend(b"Host: ");
            head.extend(target.url_host().bytes());
            if target.port != 80 {
                head.extend(format!(":{}", target.port).bytes());
            }
            head.extend(b"\r\n");
        }
        let body = copy_headers(lines, &mut head)?;
        head.extend(b"Connection: close\r\n\r\n");
        Some(Request {
            target,
            message: Some(Message { head, body }),
        })
    }
}

/// Adds the headers that are for the server to `head`. `None` if one of them is
/// unusual. The lines are without their ends, or `None` if that was unusual.
fn copy_headers<'a>(
    lines: impl Iterator<Item = Option<&'a [u8]>>,
    head: &mut Vec<u8>,
) -> Option<Body> {
    let mut body = None;
    for line in lines {
        let line = line?;
        // The end of the head.
        if line.is_empty() {
            break;
        }
        let colon = line.iter().position(|byte| *byte == b':')?;
        let (name, value) = (&line[..colon], &line[colon + 1..]);
        let is_usual =
            |byte: &u8| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(byte);
        if name.is_empty()
            || !name.iter().all(is_usual)
            || value.iter().any(|b| b"\r\0".contains(b))
        {
            return None;
        }
        match str::from_utf8(name).ok()?.to_ascii_lowercase().as_str() {
            // Between the client and the proxy only, or replaced.
            "host" | "connection" | "keep-alive" | "upgrade" => continue,
            name if name.starts_with("proxy-") => continue,
            name @ ("content-length" | "transfer-encoding") => {
                let value = str::from_utf8(value).ok()?.trim_matches([' ', '\t']);
                let new = match name {
                    "content-length" => Body::Length(number(value)?),
                    "transfer-encoding" if value.eq_ignore_ascii_case("chunked") => Body::Chunked,
                    _ => return None,
                };
                // With two of them, the server might go by the other one.
                if body.replace(new).is_some() {
                    return None;
                }
            }
            _ => {}
        }
        head.extend(line);
        head.extend(b"\r\n");
    }
    Some(body.unwrap_or(Body::Length(0)))
}

/// Sends one request to the server and copies the answer back, until the client
/// leaves or the server ends.
async fn pass_on(client: BufReader<UnixStream>, server: TcpStream, message: Message) {
    let (from_client, mut to_client) = tokio::io::split(client);
    let (mut from_server, mut to_server) = tokio::io::split(server);
    let mut from_client = BufReader::new(from_client);
    let sending = async {
        // Fails if the server ends early. It may have answered before that.
        let _ = send(&mut from_client, &mut to_server, &message).await;
        // A client may use the connection again, for another site. Nobody has checked
        // that one, so it gets no answer. This only waits until the client leaves.
        let _ = tokio::io::copy(&mut from_client, &mut tokio::io::sink()).await;
    };
    let answering = async {
        let _ = tokio::io::copy(&mut from_server, &mut to_client).await;
        let _ = to_client.shutdown().await;
        // As in `refuse`, for a client that sends everything before it reads.
        sleep(HEAD_TIME_LIMIT).await;
    };
    tokio::select! {
        () = sending => {}
        () = answering => {}
    }
}

/// Sends the head and as much of what the client sends as belongs to the request.
async fn send(
    client: &mut (impl AsyncBufRead + Unpin),
    server: &mut (impl AsyncWrite + Unpin),
    message: &Message,
) -> io::Result<()> {
    server.write_all(&message.head).await?;
    match message.body {
        Body::Length(length) => {
            tokio::io::copy(&mut client.take(length), server).await?;
        }
        Body::Chunked => {
            loop {
                let line = read_line(client).await?;
                let size = chunk_size(&line).ok_or(io::ErrorKind::InvalidData)?;
                server.write_all(line.as_bytes()).await?;
                if size == 0 {
                    break;
                }
                // With the end of the line after it.
                let length = size.saturating_add(2);
                tokio::io::copy(&mut (&mut *client).take(length), server).await?;
            }
            loop {
                let line = read_line(client).await?;
                server.write_all(line.as_bytes()).await?;
                if line == "\r\n" {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// The next line, with its end.
async fn read_line(client: &mut (impl AsyncBufRead + Unpin)) -> io::Result<String> {
    let mut line = String::new();
    client.take(MAX_HEAD_BYTES).read_line(&mut line).await?;
    match line.ends_with("\r\n") {
        true => Ok(line),
        false => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// The number at the start of a chunk. After it may come spaces and an extension.
fn chunk_size(line: &str) -> Option<u64> {
    let size = line.strip_suffix("\r\n")?.split(';').next()?;
    let size = size.trim_end_matches([' ', '\t']);
    // `from_str_radix` would also take a sign.
    let digits = size.bytes().all(|byte| byte.is_ascii_hexdigit());
    digits.then(|| u64::from_str_radix(size, 16).ok()).flatten()
}

/// Ends a request with a status and, if `reason` is not empty, a line that says
/// why.
async fn refuse(mut client: BufReader<UnixStream>, status: &str, reason: &str) {
    let (name, value) = REFUSAL_MARK;
    let (kind, body) = match reason {
        "" => (String::new(), String::new()),
        _ => (
            format!("Content-Type: text/plain\r\n{name}: {value}\r\n"),
            format!("AI Agent Manager: {reason}\n"),
        ),
    };
    let length = body.len();
    let answer = format!(
        "HTTP/1.1 {status}\r\n{kind}Content-Length: {length}\r\nConnection: close\r\n\r\n{body}"
    );
    let _ = timeout(HEAD_TIME_LIMIT, async {
        client.write_all(answer.as_bytes()).await?;
        client.shutdown().await?;
        // Closing before the client has sent everything could lose the answer.
        tokio::io::copy(&mut client, &mut tokio::io::sink()).await
    })
    .await;
}

async fn open_tunnel(mut client: BufReader<UnixStream>, server: TcpStream) {
    let established = b"HTTP/1.1 200 Connection Established\r\n\r\n";
    if client.write_all(established).await.is_ok() {
        tunnel(client, server).await;
    }
}

/// Copies both ways until either side ends, and then closes both.
pub(super) async fn tunnel(
    a: impl AsyncRead + AsyncWrite + Unpin,
    b: impl AsyncRead + AsyncWrite + Unpin,
) {
    let (mut from_a, mut to_a) = tokio::io::split(a);
    let (mut from_b, mut to_b) = tokio::io::split(b);
    tokio::select! {
        _ = tokio::io::copy(&mut from_a, &mut to_b) => {}
        _ = tokio::io::copy(&mut from_b, &mut to_a) => {}
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use tokio::net::{TcpListener, TcpSocket};
    use tokio::time::Instant;

    use super::*;
    use crate::access::Site;

    /// Far more than anything here needs, so that a test fails instead of hanging.
    const PATIENCE: Duration = Duration::from_secs(20);
    const ESTABLISHED: &str = "HTTP/1.1 200 Connection Established\r\n\r\n";
    const ANSWER: &str = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nHello.";

    /// A gate for a test with one server, to which every name leads.
    fn gate(sites: &[(&str, Option<u16>)], server: SocketAddr) -> Arc<Gate> {
        let site = |(host, port): &(&str, Option<u16>)| Site {
            host: host.to_string(),
            port: *port,
        };
        let reach = Reach::Sites(sites.iter().map(site).collect());
        let lookup = move |_: &str, _| vec![(server, true)];
        Arc::new(Gate::with_lookup(reach, Vec::new(), lookup))
    }

    async fn listen() -> (TcpListener, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        (listener, address)
    }

    /// A connection to a proxy with `gate`.
    fn connect(gate: &Arc<Gate>) -> UnixStream {
        let (client, inside) = UnixStream::pair().unwrap();
        tokio::spawn(serve(inside, gate.clone()));
        client
    }

    async fn rest(stream: &mut (impl AsyncRead + Unpin)) -> String {
        let mut rest = Vec::new();
        let reading = timeout(PATIENCE, stream.read_to_end(&mut rest)).await;
        reading.expect("the connection stayed open").unwrap();
        String::from_utf8(rest).unwrap()
    }

    /// Sends a request and reads until the proxy closes.
    async fn ask(gate: &Arc<Gate>, request: &str) -> String {
        let mut client = connect(gate);
        client.write_all(request.as_bytes()).await.unwrap();
        rest(&mut client).await
    }

    /// Checks what a server at `example.com` gets if a client sends `request`.
    async fn assert_passed_on(request: &str, expected: &str) {
        let (listener, address) = listen().await;
        let sites = [("example.com", None), ("example.com", Some(8080))];
        let mut client = connect(&gate(&sites, address));
        let mut received = vec![0; expected.len()];

        let receiving = async {
            let (mut server, _) = listener.accept().await.unwrap();
            server.read_exact(&mut received).await.unwrap();
            server
        };
        let sending = async {
            // In pieces that end nowhere in particular.
            for piece in request.as_bytes().chunks(7) {
                client.write_all(piece).await.unwrap();
                tokio::task::yield_now().await;
            }
        };
        let both = async { tokio::join!(receiving, sending) };
        let both = timeout(PATIENCE, both).await;
        let (mut server, ()) = both.unwrap_or_else(|_| panic!("too little for {request:?}"));
        server.write_all(ANSWER.as_bytes()).await.unwrap();
        server.shutdown().await.unwrap();

        assert_eq!(rest(&mut client).await, ANSWER);
        drop(client);
        let more = rest(&mut server).await;
        assert_eq!(String::from_utf8(received).unwrap() + &more, expected);
    }

    #[tokio::test]
    async fn sites_reach_only_what_they_cover() {
        let (listener, address) = listen().await;
        tokio::spawn(async move {
            while let Ok((mut server, _)) = listener.accept().await {
                server.write_all(ANSWER.as_bytes()).await.unwrap();
            }
        });
        let gate = gate(
            &[("example.com", None), ("example.org", Some(8080))],
            address,
        );

        for target in [
            "example.com:443",
            "example.com:80",
            "WWW.Example.com.:443",
            "example.org:8080",
        ] {
            for version in ["1.0", "1.1"] {
                let request = format!("CONNECT {target} HTTP/{version}\r\nHost: x\r\n\r\n");
                let answer = ask(&gate, &request).await;
                assert_eq!(answer, format!("{ESTABLISHED}{ANSWER}"), "{target}");
            }
        }
        for address in [
            "example.com",
            "www.example.com:443",
            "EXAMPLE.com.:80",
            "example.org:8080",
        ] {
            let request = format!("GET http://{address}/ HTTP/1.1\r\n\r\n");
            assert_eq!(ask(&gate, &request).await, ANSWER, "{address}");
        }

        for (target, shown) in [
            ("example.net:443", "example.net"),
            ("example.net:80", "example.net"),
            ("badexample.com:443", "badexample.com"),
            ("example.com.example.net:443", "example.com.example.net"),
            ("example.com:8080", "example.com:8080"),
            ("example.org:443", "example.org"),
            ("1.1.1.1:443", "1.1.1.1"),
        ] {
            let body =
                format!("AI Agent Manager: {shown} is not one of the sites of this agent.\n");
            let expected = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\n\
                 Proxy-Status: ai-agent-manager\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let tunnel = format!("CONNECT {target} HTTP/1.1\r\n\r\n");
            assert_eq!(ask(&gate, &tunnel).await, expected);
            let plain = format!("GET http://{target}/ HTTP/1.1\r\nHost: example.com\r\n\r\n");
            assert_eq!(ask(&gate, &plain).await, expected);
        }
    }

    #[tokio::test]
    async fn the_answer_says_why_it_is_refused() {
        // Bound until the end, so that nobody else gets the port, and nothing listens there.
        let bound = TcpSocket::new_v4().unwrap();
        bound.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let closed = bound.local_addr().unwrap();
        let lookup = move |host: &str, port| match host {
            "local.example" => vec![(SocketAddr::from(([127, 0, 0, 1], port)), false)],
            "closed.example" => vec![(closed, true)],
            _ => Vec::new(),
        };
        let app = vec!["app.example".to_owned()];
        let gate = Arc::new(Gate::with_lookup(Reach::Public, app, lookup));

        for (target, status, reason) in [
            (
                "local.example:443",
                "403 Forbidden",
                "local.example is in the local network or not public.",
            ),
            (
                "app.example:443",
                "403 Forbidden",
                "app.example is this app.",
            ),
            (
                "example.com:25",
                "403 Forbidden",
                "example.com:25 cannot be reached, because port 25 is closed.",
            ),
            (
                "a_b.example:443",
                "403 Forbidden",
                "an unusual address is not allowed.",
            ),
            (
                "missing.example:443",
                "502 Bad Gateway",
                "missing.example could not be found.",
            ),
            (
                "closed.example:443",
                "502 Bad Gateway",
                "closed.example gave no answer.",
            ),
        ] {
            let answer = ask(&gate, &format!("CONNECT {target} HTTP/1.1\r\n\r\n")).await;
            assert!(
                answer.starts_with(&format!("HTTP/1.1 {status}\r\n")),
                "{answer}"
            );
            assert!(
                answer.ends_with(&format!("\r\n\r\nAI Agent Manager: {reason}\n")),
                "{answer}"
            );
        }
    }

    #[tokio::test]
    async fn plain_http_is_passed_on() {
        assert_passed_on(
            "GET http://example.com/a?b HTTP/1.1\r\n\
             Host: other.example\r\n\
             User-Agent: test\r\n\
             Proxy-Connection: Keep-Alive\r\n\
             PROXY-Authorization: Basic eDp5\r\n\
             Connection: keep-alive, Upgrade\r\n\
             Keep-Alive: timeout=5\r\n\
             Upgrade: h2c\r\n\
             Accept:*/*\r\n\r\n",
            "GET /a?b HTTP/1.1\r\n\
             Host: example.com\r\n\
             User-Agent: test\r\n\
             Accept:*/*\r\n\
             Connection: close\r\n\r\n",
        )
        .await;
        for (address, path, host) in [
            ("http://example.com", "/", "example.com"),
            (
                "HTTP://EXAMPLE.com.:80?q=http://x/",
                "/?q=http://x/",
                "example.com",
            ),
            ("http://www.example.com:443/", "/", "www.example.com:443"),
            (
                "http://example.com:8080//b/../c",
                "//b/../c",
                "example.com:8080",
            ),
        ] {
            let request = format!("HEAD {address} HTTP/1.0\r\n\r\n");
            let expected =
                format!("HEAD {path} HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n");
            assert_passed_on(&request, &expected).await;
        }
    }

    #[tokio::test]
    async fn only_one_request_is_passed_on() {
        // A client may use the connection again, for any other site.
        let second = "GET http://example.net/ HTTP/1.1\r\nCookie: a=b\r\n\r\n";
        for (headers, body) in [
            ("", ""),
            ("Content-Length: 0\r\n", ""),
            ("Content-Length: 12\r\n", "Hello world."),
            ("content-length:  5\t\r\n", "a\r\n\r\n"),
            (
                "Transfer-Encoding: Chunked\r\n",
                "5\r\nHello\r\nC;a=b\r\n0\r\n\r\nworld\r\n\r\n0\r\n\r\n",
            ),
            (
                "Transfer-Encoding: chunked\r\n",
                "0a\r\n0123456789\r\n000\r\nTrailer: x\r\n\r\n",
            ),
        ] {
            let request =
                format!("POST http://example.com/ HTTP/1.1\r\n{headers}\r\n{body}{second}");
            let expected = format!(
                "POST / HTTP/1.1\r\nHost: example.com\r\n{headers}Connection: close\r\n\r\n{body}"
            );
            assert_passed_on(&request, &expected).await;
        }
    }

    #[tokio::test]
    async fn an_unusual_chunk_is_not_passed_on() {
        let head = "Transfer-Encoding: chunked\r\n";
        let request = format!("POST http://example.com/ HTTP/1.1\r\n{head}\r\n");
        let expected =
            format!("POST / HTTP/1.1\r\nHost: example.com\r\n{head}Connection: close\r\n\r\n");
        for size in [
            "+5",
            "-5",
            "0x5",
            " 5",
            "5\u{b}",
            "",
            ";a=b",
            "g",
            "fffffffffffffffff",
        ] {
            let body = format!("{size}\r\nHello\r\n0\r\n\r\n");
            assert_passed_on(&(request.clone() + &body), &expected).await;
        }
    }

    #[tokio::test]
    async fn a_request_that_can_be_read_in_two_ways_is_refused() {
        let (listener, address) = listen().await;
        let gate = gate(&[("example.com", None)], address);
        let mut requests = Vec::new();
        for line in [
            "GET / HTTP/1.1",
            "GET example.com/ HTTP/1.1",
            "GET //example.com/ HTTP/1.1",
            "GET https://example.com/ HTTP/1.1",
            "GET http:/example.com/ HTTP/1.1",
            "GET  http://example.com/ HTTP/1.1",
            "GET http://example.com/ HTTP/1.1 ",
            "GET http://example.com/a b HTTP/1.1",
            "GET http://example.com/a\tb HTTP/1.1",
            "GET http://example.com/a\rb HTTP/1.1",
            "GET http://example.com/ HTTP/2.0",
            "GET http://example.com/",
            "get http://example.com/ HTTP/1.1",
            " http://example.com/ HTTP/1.1",
            "connect example.com:443 HTTP/1.1",
            "CONNECT  example.com:443 HTTP/1.1",
            "CONNECT example.com:443",
            "",
        ] {
            requests.push(format!("{line}\r\nHost: example.com\r\n\r\n"));
        }
        for headers in [
            "Content-Length: 5\r\nTransfer-Encoding: chunked",
            "Transfer-Encoding: chunked\r\nContent-Length: 5",
            "Content-Length: 5\r\nContent-Length: 5",
            "Content-Length: 5, 5",
            "Content-Length: +5",
            "Content-Length: 0x5",
            "Content-Length:",
            "Content-Length: 99999999999999999999",
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked",
            "Transfer-Encoding: gzip, chunked",
            "Transfer-Encoding: identity",
            "Transfer-Encoding : chunked",
            " Transfer-Encoding: chunked",
            "X: a\r\n folded: b",
            "X: a\nTransfer-Encoding: chunked",
            "X: a\rTransfer-Encoding: chunked",
            "X: a\0",
            "no colon",
            ": no name",
            "ñ: x",
        ] {
            let line = "POST http://example.com/ HTTP/1.1";
            requests.push(format!("{line}\r\n{headers}\r\n\r\nHello"));
        }
        // Longer than a head may be.
        let long = "x".repeat(8 * 1024);
        requests.push(format!(
            "GET http://example.com/ HTTP/1.1\r\nX: {long}\r\n\r\n"
        ));

        for request in &requests {
            let answer = ask(&gate, request).await;
            assert!(
                answer.starts_with("HTTP/1.1 400 Bad Request\r\n"),
                "{request:?}: {answer}"
            );
            let reason = "\r\n\r\nAI Agent Manager: this request is too long or not understood.\n";
            assert!(answer.ends_with(reason), "{answer}");
        }
        assert_eq!(gate.visits(), []);
        let connection = timeout(Duration::from_millis(50), listener.accept()).await;
        assert!(connection.is_err(), "the server was reached");
    }

    #[tokio::test]
    async fn an_answer_that_comes_before_the_end_of_the_request_arrives() {
        let (listener, address) = listen().await;
        let gate = gate(&[("example.com", None)], address);
        let mut client = connect(&gate);
        let head = "POST http://example.com/ HTTP/1.1\r\nContent-Length: 100000000\r\n\r\n";
        client.write_all(head.as_bytes()).await.unwrap();
        let (mut server, _) = listener.accept().await.unwrap();
        server.write_all(ANSWER.as_bytes()).await.unwrap();
        drop(server);
        sleep(Duration::from_millis(50)).await;

        // Many clients send everything before they read.
        client.write_all(&vec![b'x'; 1024 * 1024]).await.unwrap();

        assert_eq!(rest(&mut client).await, ANSWER);
    }

    #[tokio::test]
    async fn a_connection_ends_when_its_client_leaves() {
        let (listener, address) = listen().await;
        let gate = gate(&[("example.com", None)], address);
        for headers in [
            "",
            "Content-Length: 5\r\n",
            "Transfer-Encoding: chunked\r\n",
        ] {
            let mut client = connect(&gate);
            let request = format!("POST http://example.com/ HTTP/1.1\r\n{headers}\r\n");
            client.write_all(request.as_bytes()).await.unwrap();
            let (mut server, _) = listener.accept().await.unwrap();

            drop(client);

            assert!(rest(&mut server).await.starts_with("POST / HTTP/1.1\r\n"));
        }
    }

    /// The clock jumps to the next timer whenever everything is waiting.
    #[tokio::test(start_paused = true)]
    async fn a_client_that_only_waits_is_left() {
        let (_listener, address) = listen().await;
        let gate = gate(&[("example.com", None)], address);
        for request in [
            "",
            "GET http://exam",
            "CONNECT example.net:443 HTTP/1.1\r\n\r\n",
        ] {
            let (mut client, inside) = UnixStream::pair().unwrap();
            client.write_all(request.as_bytes()).await.unwrap();
            let start = Instant::now();

            serve(inside, gate.clone()).await;

            assert_eq!(start.elapsed().as_secs(), 10, "{request}");
        }
    }
}
