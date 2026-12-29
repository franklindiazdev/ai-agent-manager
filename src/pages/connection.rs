//! The way to a browser. It carries messages of JSON in both directions: over a pipe, with
//! a zero byte after each one, or over a WebSocket (RFC 6455).

use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use anyhow::ensure;
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;

use super::browser::{Broken, failed};
use super::{TOO_LARGE, USE_A_COMMAND};

/// A page can need six times its length as JSON.
pub(super) const MAX_MESSAGE_BYTES: usize = 32 << 20;
/// Of all messages together, because a page can cause any number of events.
const MAX_BYTES_IN_ALL: usize = 256 << 20;
/// Of the answer that opens a WebSocket.
const MAX_HEAD_BYTES: usize = 8 << 10;

const TEXT: u8 = 1;
const BINARY: u8 = 2;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;
/// The longest that a message about the connection itself may be.
const MAX_CONTROL_BYTES: u8 = 125;

pub(super) struct Connection {
    stream: BufReader<Stream>,
    /// `None` for a pipe.
    frames: Option<Frames>,
    /// The start of a message.
    unfinished: Vec<u8>,
    received: usize,
}

enum Stream {
    Pipe(UnixStream),
    Socket(TcpStream),
}

impl Connection {
    pub(super) fn pipe(stream: UnixStream) -> Connection {
        Connection::new(Stream::Pipe(stream), None)
    }

    /// Opens a WebSocket of a program on this computer.
    pub(super) fn web_socket(port: u16, path: &str, end: Instant) -> anyhow::Result<Connection> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&address, time_until(end))?;
        // Each message is waited for.
        stream.set_nodelay(true)?;
        let mut connection = Connection::new(Stream::Socket(stream), Some(Frames::default()));

        let mut key = [0; 16];
        getrandom::fill(&mut key)?;
        let key = BASE64_STANDARD.encode(key);
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        connection.write(request.as_bytes(), end)?;
        // The answer to the key is not checked. It is there to notice a server or a proxy
        // that does not know what it is asked for, and this one was started for it.
        let head = connection.read_head(end)?;
        ensure!(
            head.starts_with(b"HTTP/1.1 101 "),
            "it does not open a WebSocket"
        );
        Ok(connection)
    }

    fn new(stream: Stream, frames: Option<Frames>) -> Connection {
        Connection {
            stream: BufReader::with_capacity(1 << 16, stream),
            frames,
            unfinished: Vec::new(),
            received: 0,
        }
    }

    /// Reads up to the empty line. What comes after it is left.
    fn read_head(&mut self, end: Instant) -> anyhow::Result<Vec<u8>> {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            ensure!(Instant::now() < end, "it does not answer");
            ensure!(head.len() < MAX_HEAD_BYTES, "its answer has no end");
            self.stream.get_ref().set_read_timeout(time_until(end))?;
            let mut byte = [0];
            match self.stream.read(&mut byte) {
                Ok(0) => return Err(io::Error::from(ErrorKind::UnexpectedEof).into()),
                Ok(_) => head.push(byte[0]),
                Err(error) if is_harmless(&error) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(head)
    }

    pub(super) fn send(&mut self, mut message: Vec<u8>, end: Instant) -> anyhow::Result<()> {
        let bytes = match &self.frames {
            Some(_) => frame(TEXT, message)?,
            None => {
                message.push(0);
                message
            }
        };
        self.write(&bytes, end)
    }

    fn write(&mut self, bytes: &[u8], end: Instant) -> anyhow::Result<()> {
        let mut stream = self.stream.get_ref();
        let sent = stream
            .set_write_timeout(time_until(end))
            .and_then(|()| stream.write_all(bytes));
        sent.map_err(|_| failed().into())
    }

    /// The next message. `None` if none came until then. One that is too large is left out,
    /// unless it is an answer.
    pub(super) fn receive(&mut self, until: Instant) -> anyhow::Result<Option<Vec<u8>>> {
        while Instant::now() < until {
            let timeout = self.stream.get_ref().set_read_timeout(time_until(until));
            timeout.map_err(|_| failed())?;
            let bytes = match self.stream.fill_buf() {
                Ok([]) => return Err(failed().into()),
                Ok(bytes) => bytes,
                Err(error) if is_harmless(&error) => continue,
                Err(_) => return Err(failed().into()),
            };
            let (used, came) = match &mut self.frames {
                Some(frames) => frames.take(bytes, &mut self.unfinished)?,
                None => take_up_to_zero(bytes, &mut self.unfinished),
            };
            self.stream.consume(used);
            self.received += used;
            // Only an answer can have the page in it. An event can be as large if a picture
            // is written into its own address.
            ensure!(
                self.unfinished.len() <= MAX_MESSAGE_BYTES
                    || !self.unfinished.starts_with(b"{\"id\""),
                "{TOO_LARGE} {USE_A_COMMAND}"
            );
            ensure!(
                self.received <= MAX_BYTES_IN_ALL,
                "This page keeps the browser too busy to be read."
            );
            match came {
                Came::Part => {}
                Came::Message => {
                    let message = std::mem::take(&mut self.unfinished);
                    if message.len() <= MAX_MESSAGE_BYTES {
                        return Ok(Some(message));
                    }
                }
                Came::Ping(content) => self.write(&frame(PONG, content)?, until)?,
            }
        }
        Ok(None)
    }
}

/// What has come with some bytes.
enum Came {
    Part,
    /// The rest of a message.
    Message,
    Ping(Vec<u8>),
}

/// Adds to a message. The rest of one that is too large is not needed.
fn add(message: &mut Vec<u8>, bytes: &[u8]) {
    if message.len() <= MAX_MESSAGE_BYTES {
        message.extend(bytes);
    }
}

/// Takes from `bytes` what belongs to the next message, and returns how many that are.
fn take_up_to_zero(bytes: &[u8], message: &mut Vec<u8>) -> (usize, Came) {
    match bytes.iter().position(|byte| *byte == 0) {
        Some(end) => {
            add(message, &bytes[..end]);
            (end + 1, Came::Message)
        }
        None => {
            add(message, bytes);
            (bytes.len(), Came::Part)
        }
    }
}

/// Where the reading of a WebSocket is. A message comes in one or more frames, and between
/// them there can be some about the connection itself.
#[derive(Default)]
struct Frames {
    /// The start of a frame, which says what it is.
    head: Vec<u8>,
    /// What is missing of the content of the frame. `None` if the head is not there yet.
    missing: Option<u64>,
    /// The content of a frame about the connection.
    control: Vec<u8>,
    is_in_message: bool,
}

impl Frames {
    /// As `take_up_to_zero`.
    fn take(&mut self, bytes: &[u8], message: &mut Vec<u8>) -> anyhow::Result<(usize, Came)> {
        let mut used = 0;
        let missing = loop {
            if let Some(missing) = self.missing {
                break missing;
            }
            let Some(byte) = bytes.get(used) else {
                return Ok((used, Came::Part));
            };
            self.head.push(*byte);
            used += 1;
            self.missing = self.content_length()?;
        };
        let here = usize::try_from(missing).unwrap_or(usize::MAX);
        let content = &bytes[used..];
        let content = &content[..here.min(content.len())];
        used += content.len();
        let (is_last, kind) = (self.head[0] & 0x80 != 0, self.head[0] & 0x0f);
        match kind >= CLOSE {
            true => self.control.extend(content),
            false => add(message, content),
        }
        let missing = missing - content.len() as u64;
        self.missing = Some(missing);
        if missing > 0 {
            return Ok((used, Came::Part));
        }

        self.head.clear();
        self.missing = None;
        let came = match kind {
            CLOSE => return Err(failed().into()),
            PING => Came::Ping(std::mem::take(&mut self.control)),
            PONG => {
                self.control.clear();
                Came::Part
            }
            _ => {
                self.is_in_message = !is_last;
                if is_last { Came::Message } else { Came::Part }
            }
        };
        Ok((used, came))
    }

    /// How much comes after the head, as soon as all of the head is there. An error if it
    /// makes no sense.
    fn content_length(&self) -> Result<Option<u64>, Broken> {
        let [first, second, more @ ..] = &self.head[..] else {
            return Ok(None);
        };
        // As soon as it shows, because what comes after nonsense may never come.
        let is_fitting = match first & 0x0f {
            // The next part of a message.
            0 => self.is_in_message,
            TEXT | BINARY => !self.is_in_message,
            CLOSE | PING | PONG => first & 0x80 != 0 && second & 0x7f <= MAX_CONTROL_BYTES,
            _ => false,
        };
        // No extension was asked for, and only the other side has to mask what it sends.
        let is_plain = first & 0x70 == 0 && second & 0x80 == 0;
        if !is_fitting || !is_plain {
            return Err(failed());
        }
        Ok(match (second & 0x7f, more) {
            (126, [a, b]) => Some(u64::from(u16::from_be_bytes([*a, *b]))),
            (126, _) => None,
            (127, more) => <[u8; 8]>::try_from(more).ok().map(u64::from_be_bytes),
            (length, _) => Some(u64::from(length)),
        })
    }
}

/// A whole message as one frame. It has to be masked, which keeps a server between the two
/// from taking it for something else.
fn frame(kind: u8, mut content: Vec<u8>) -> anyhow::Result<Vec<u8>> {
    let mut frame = vec![0x80 | kind];
    match content.len() {
        length @ ..126 => frame.push(0x80 | length as u8),
        length @ 126..=0xffff => {
            frame.push(0x80 | 126);
            frame.extend((length as u16).to_be_bytes());
        }
        length => {
            frame.push(0x80 | 127);
            frame.extend((length as u64).to_be_bytes());
        }
    }
    let mut mask = [0; 4];
    getrandom::fill(&mut mask).map_err(|_| failed())?;
    frame.extend(mask);
    for (byte, mask) in content.iter_mut().zip(mask.iter().cycle()) {
        *byte ^= mask;
    }
    frame.extend(content);
    Ok(frame)
}

impl Stream {
    fn set_read_timeout(&self, time: Duration) -> io::Result<()> {
        match self {
            Stream::Pipe(stream) => stream.set_read_timeout(Some(time)),
            Stream::Socket(stream) => stream.set_read_timeout(Some(time)),
        }
    }

    fn set_write_timeout(&self, time: Duration) -> io::Result<()> {
        match self {
            Stream::Pipe(stream) => stream.set_write_timeout(Some(time)),
            Stream::Socket(stream) => stream.set_write_timeout(Some(time)),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Pipe(stream) => stream.read(bytes),
            Stream::Socket(stream) => stream.read(bytes),
        }
    }
}

impl Write for &Stream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Pipe(stream) => (&mut &*stream).write(bytes),
            Stream::Socket(stream) => (&mut &*stream).write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Never nothing, because a connection does not take that as a limit.
fn time_until(end: Instant) -> Duration {
    let left = end.saturating_duration_since(Instant::now());
    left.max(Duration::from_millis(1))
}

/// Whether reading can go on after it.
fn is_harmless(error: &io::Error) -> bool {
    // The first two are the end of the time.
    [
        ErrorKind::WouldBlock,
        ErrorKind::TimedOut,
        ErrorKind::Interrupted,
    ]
    .contains(&error.kind())
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread::{self, JoinHandle};

    use super::*;

    const PATIENCE: Duration = Duration::from_secs(20);
    const OPENED: &str = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n";

    /// A server for one connection. It answers with `head`, and `serve` does the rest.
    fn server<T: Send + 'static>(
        head: &'static str,
        serve: impl FnOnce(TcpStream, String) -> T + Send + 'static,
    ) -> (u16, JoinHandle<T>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let serving = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(PATIENCE)).unwrap();
            let mut asked = Vec::new();
            while !asked.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                asked.push(byte[0]);
            }
            stream.write_all(head.as_bytes()).unwrap();
            serve(stream, String::from_utf8(asked).unwrap())
        });
        (port, serving)
    }

    fn open(port: u16) -> anyhow::Result<Connection> {
        Connection::web_socket(port, "/devtools/browser", Instant::now() + PATIENCE)
    }

    fn next(connection: &mut Connection) -> anyhow::Result<Option<Vec<u8>>> {
        connection.receive(Instant::now() + PATIENCE)
    }

    /// What a server sends: a frame without a mask.
    fn sent(first: u8, content: &[u8]) -> Vec<u8> {
        let length = content.len();
        let mut frame = vec![first];
        match length {
            ..126 => frame.push(length as u8),
            126..=0xffff => frame.extend([&[126][..], &(length as u16).to_be_bytes()].concat()),
            _ => frame.extend([&[127][..], &(length as u64).to_be_bytes()].concat()),
        }
        [&frame, content].concat()
    }

    /// Reads a frame of the client, which has to be masked.
    fn read_frame(stream: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut read = |count: usize| {
            let mut bytes = vec![0; count];
            stream.read_exact(&mut bytes).unwrap();
            bytes
        };
        let head = read(2);
        assert_eq!(head[1] & 0x80, 0x80, "it is not masked");
        let length = match head[1] & 0x7f {
            126 => usize::from(u16::from_be_bytes(read(2).try_into().unwrap())),
            127 => u64::from_be_bytes(read(8).try_into().unwrap()) as usize,
            length => usize::from(length),
        };
        let mask = read(4);
        let content = read(length).into_iter().zip(mask.into_iter().cycle());
        (head[0], content.map(|(byte, mask)| byte ^ mask).collect())
    }

    #[test]
    fn messages_of_every_size_go_both_ways() {
        let sizes = [0, 1, 125, 126, 127, 65_535, 65_536, 300_000];
        let text = |size: usize| (0..size).map(|n| b'a' + (n % 26) as u8).collect::<Vec<_>>();
        let (port, serving) = server(OPENED, move |mut stream, asked| {
            for size in sizes {
                let (first, content) = read_frame(&mut stream);
                assert_eq!((first, content == text(size)), (0x81, true), "{size}");
                stream.write_all(&sent(0x81, &content)).unwrap();
            }
            asked
        });

        let mut connection = open(port).unwrap();
        for size in sizes {
            let end = Instant::now() + PATIENCE;
            connection.send(text(size), end).unwrap();
            assert!(next(&mut connection).unwrap() == Some(text(size)), "{size}");
        }

        let asked = serving.join().unwrap();
        assert!(
            asked.starts_with("GET /devtools/browser HTTP/1.1\r\n"),
            "{asked}"
        );
        assert!(
            asked.contains(&format!("\r\nHost: 127.0.0.1:{port}\r\n")),
            "{asked}"
        );
        assert!(
            asked.contains("\r\nSec-WebSocket-Version: 13\r\n"),
            "{asked}"
        );
    }

    #[test]
    fn a_message_can_come_in_pieces_with_others_in_between() {
        let (port, serving) = server(OPENED, |mut stream, _| {
            let all = [
                sent(0x01, b"{\"a\":"),
                sent(0x89, b"are you there"),
                sent(0x00, b"\"b"),
                sent(0x8a, b"nobody asked"),
                sent(0x80, b"\"}"),
                sent(0x82, b"{}"),
            ];
            // One after another, so that each reading ends somewhere else.
            for byte in all.concat() {
                stream.write_all(&[byte]).unwrap();
            }
            read_frame(&mut stream)
        });

        let mut connection = open(port).unwrap();

        assert_eq!(next(&mut connection).unwrap().unwrap(), b"{\"a\":\"b\"}");
        assert_eq!(next(&mut connection).unwrap().unwrap(), b"{}");
        assert_eq!(serving.join().unwrap(), (0x8a, b"are you there".to_vec()));
    }

    #[test]
    fn waiting_ends_in_time_and_goes_on_later() {
        let (port, serving) = server(OPENED, |mut stream, _| {
            let message = sent(0x81, b"[1, 2]");
            stream.write_all(&message[..4]).unwrap();
            // Until the client has waited in vain.
            assert_eq!(read_frame(&mut stream).1, b"go on");
            stream.write_all(&message[4..]).unwrap();
        });

        let mut connection = open(port).unwrap();
        let end = Instant::now() + Duration::from_millis(100);

        assert_eq!(connection.receive(end).unwrap(), None);
        connection
            .send(b"go on".to_vec(), Instant::now() + PATIENCE)
            .unwrap();
        assert_eq!(next(&mut connection).unwrap().unwrap(), b"[1, 2]");
        serving.join().unwrap();
    }

    #[test]
    fn what_makes_no_sense_is_the_end() {
        let wrong = [
            ("a close", sent(0x88, b"")),
            ("no more", Vec::new()),
            ("a mask", vec![0x81, 0x80, 0, 0, 0, 0]),
            ("an extension", sent(0xc1, b"{}")),
            ("an unknown kind", sent(0x83, b"{}")),
            ("a part of nothing", sent(0x80, b"{}")),
            (
                "a message in another",
                [sent(0x01, b"{"), sent(0x81, b"{}")].concat(),
            ),
            ("a ping in pieces", sent(0x09, b"x")),
            ("a long ping", sent(0x89, &[b'x'; 126])),
            ("only the start of nonsense", vec![0xff, 0xff]),
        ];
        for (name, bytes) in wrong {
            let (port, serving) = server(OPENED, move |mut stream, _| {
                stream.write_all(&bytes).unwrap();
                // It stays until the client goes, except where that is what is wrong.
                (!bytes.is_empty()).then(|| stream.read(&mut [0]))
            });
            let mut connection = open(port).unwrap();

            let error = next(&mut connection).unwrap_err();
            drop(connection);

            assert!(error.is::<Broken>(), "{name}: {error:#}");
            serving.join().unwrap();
        }
    }

    #[test]
    fn only_an_answer_that_is_too_large_is_an_error() {
        let event = |start: &str| [start.as_bytes(), &vec![b' '; MAX_MESSAGE_BYTES]].concat();
        let (port, serving) = server(OPENED, move |mut stream, _| {
            for message in [&event("{\"method\"")[..], b"{}", &event("{\"id\"")] {
                // The client leaves before the end.
                let _ = stream.write_all(&sent(0x81, message));
            }
        });
        let mut connection = open(port).unwrap();

        assert_eq!(next(&mut connection).unwrap().unwrap(), b"{}");
        let error = next(&mut connection).unwrap_err();
        assert_eq!(error.to_string(), format!("{TOO_LARGE} {USE_A_COMMAND}"));
        drop(connection);
        serving.join().unwrap();
    }

    #[test]
    fn another_answer_opens_nothing() {
        const ENDLESS: &str = "HTTP/1.1 101 Switching Protocols\r\n";
        for head in [
            "HTTP/1.1 403 Forbidden\r\n\r\n",
            "hello\r\n\r\n",
            "",
            ENDLESS,
        ] {
            let (port, serving) = server(head, |_, _| ());
            assert!(open(port).is_err(), "{head}");
            serving.join().unwrap();
        }
        let (port, serving) = server(ENDLESS, |mut stream, _| {
            let _ = stream.write_all(&vec![b'x'; 2 * MAX_HEAD_BYTES]);
        });
        assert!(open(port).is_err());
        serving.join().unwrap();
    }
}
