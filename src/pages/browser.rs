//! Opens a page in a browser, which runs its scripts.
//!
//! The browser is steered over the Chrome DevTools Protocol: JSON, with a zero byte after
//! each message, over two open files. A page is text of strangers, so nothing that it says
//! about itself counts here. Where it is from, its status and why it could not be opened
//! only come from the events of the browser.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail, ensure};
use serde::de::{Deserializer, Error, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::json;
use ureq::http::StatusCode;

use super::address::Address;
use super::{
    Kind, LEADS_NOWHERE, MAX_BYTES, MAX_REDIRECTS, TOO_LARGE, USE_A_COMMAND, cannot_reach, kind_of,
    not_found,
};
use crate::sandbox::{REFUSAL_MARK, keep_open};

/// How long the scripts of a page may work, by the clock of the page and without the time
/// in which it waits for a site. Many only begin after a while, and nothing tells that they
/// will.
const TIME_FOR_SCRIPTS: Duration = Duration::from_secs(6);
/// That clock goes in steps, in milliseconds. Between them, this program sees what the page
/// waits for.
const STEP: u64 = 100;
/// How much faster than ours that clock goes while the page waits for nothing. Not at once,
/// because not everything that takes time shows, for example the work of another thread.
const HASTE: u32 = 10;
/// Of ours, after a page and its scripts have arrived. Many go on asking for news after
/// everything else is there, and some wait for a picture that never comes.
const PATIENCE: Duration = Duration::from_secs(8);
/// Of ours, after a page has arrived, also if its scripts never stop coming. Another page
/// that it leads to must have come after the same time.
const MAX_PATIENCE: Duration = Duration::from_secs(15);
/// A page that has led on so often would do it without end.
const MAX_DOCUMENTS: usize = MAX_REDIRECTS + 1;
/// A page can need six times its length as JSON.
const MAX_MESSAGE_BYTES: usize = 32 << 20;
/// Of all messages together, because a page can cause any number of events.
const MAX_BYTES_IN_ALL: usize = 256 << 20;

const FAILED: &str = "The browser failed on this page.";

/// What an address led to.
pub(super) struct Opened {
    pub address: Address,
    pub status: StatusCode,
    pub media_type: String,
    pub size: Option<u64>,
    /// `None` if it is not a page but a file.
    pub html: Option<String>,
}

/// Opens an address in the browser that `program` starts. Whatever that has started ends
/// with it. An error is a sentence of this program, without any text of the page.
pub(super) fn open(
    program: &Path,
    home: &Path,
    address: &Address,
    time_limit: Duration,
) -> anyhow::Result<Opened> {
    let not_started = |_| anyhow!("The browser could not be started.");
    let mut browser = Browser::start(program, home, time_limit).map_err(not_started)?;
    browser.prepare().map_err(not_started)?;
    browser.open(address)
}

struct Browser {
    process: Child,
    connection: BufReader<UnixStream>,
    /// The start of a message.
    unfinished: Vec<u8>,
    received: usize,
    /// How many commands were sent. This is also the number of the last one.
    commands: u64,
    time_limit: Duration,
    end: Instant,
    tab: Tab,
}

/// The place of the page in the browser, and what the browser has told about it.
#[derive(Default)]
struct Tab {
    /// `None` until there is one.
    session: Option<String>,
    /// The main frame. The others are parts of the page, such as advertisements.
    frame: String,
    shown: Option<Document>,
    /// What is on its way to take the place of `shown`.
    next: Option<Document>,
    /// How many were shown.
    documents: usize,
    /// When all of `shown` was there.
    arrived: Option<Instant>,
    /// The same, or when the last of its scripts came after that.
    renewed: Option<Instant>,
    /// Whether everything is there that `shown` needs from the start, also its frames, or
    /// will never be.
    has_loaded: bool,
    /// What `shown` has asked for and is not there yet.
    awaited: HashSet<String>,
    /// The addresses of `shown`, its frames and all their scripts, with whether `shown`
    /// itself has it.
    scripts: HashMap<String, bool>,
    clock: Clock,
}

/// The clock of `shown`. It stands still between its steps.
#[derive(Default)]
struct Clock {
    /// Only of the steps in which the page waited for nothing.
    time: Duration,
    /// When it began its last step, by our clock.
    began: Option<Instant>,
    is_going: bool,
    /// Whether the page waited for nothing before its last step.
    was_quiet: bool,
}

#[derive(Default)]
struct Document {
    /// The name that the browser gives to it.
    loader: String,
    address: String,
    /// When the browser asked for it.
    asked: Option<Instant>,
    response: Option<Response>,
    /// Why it could not be opened, in the words of the browser.
    problem: Option<String>,
    /// Whether the browser goes on with what it shows, for example after a download.
    is_given_up: bool,
}

/// What a browser sends: the result of a command, or an event.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    /// Of the command.
    id: Option<u64>,
    /// `None` if the command failed.
    result: Option<Outcome>,
    /// Only an event has one.
    #[serde(default)]
    method: String,
    #[serde(default)]
    params: Event,
    session_id: Option<String>,
}

/// The parts of all results that are needed.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Outcome {
    target_id: String,
    session_id: String,
    error_text: Option<String>,
    is_download: bool,
    root: Node,
    #[serde(rename = "outerHTML")]
    outer_html: Html,
}

/// The parts of all events that are needed.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Event {
    frame_id: String,
    loader_id: String,
    request_id: String,
    #[serde(rename = "type")]
    kind: String,
    url: String,
    error_text: String,
    canceled: bool,
    request: Request,
    response: Response,
    frame: Frame,
    initiator: Initiator,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Node {
    node_id: u64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Request {
    url: String,
}

/// What has asked for something.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Initiator {
    stack: Stack,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Stack {
    call_frames: Vec<Call>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Call {
    /// Of the script, or of the page that it is written in.
    url: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Response {
    status: u16,
    mime_type: String,
    headers: HashMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Frame {
    id: String,
    loader_id: String,
    url: String,
    /// With its `#`.
    url_fragment: String,
    /// What was to be opened, if this is a page of the browser about an error.
    unreachable_url: Option<String>,
}

/// The text of a page. A script can write half a character into it, for which a `String`
/// would refuse the whole message.
#[derive(Default)]
struct Html(String);

impl<'de> Deserialize<'de> for Html {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Html, D::Error> {
        struct Text;
        impl Visitor<'_> for Text {
            type Value = Html;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("text")
            }

            fn visit_bytes<E: Error>(self, text: &[u8]) -> Result<Html, E> {
                Ok(Html(String::from_utf8_lossy(text).into_owned()))
            }
        }
        deserializer.deserialize_bytes(Text)
    }
}

impl Browser {
    fn start(program: &Path, home: &Path, time_limit: Duration) -> anyhow::Result<Browser> {
        let mut profile = OsString::from("--user-data-dir=");
        profile.push(new_folder(home)?);
        // This takes the numbers 3 and 4 if they are free. So nothing that is opened after
        // it has one of them.
        let (connection, other_end) = UnixStream::pair()?;
        // The browser reads its commands from the first one and writes to the second one.
        let connect = move || {
            [3, 4].into_iter().try_for_each(|number| {
                // SAFETY: takes no pointers.
                match unsafe { libc::dup2(other_end.as_raw_fd(), number) } {
                    -1 => Err(io::Error::last_os_error()),
                    // It may have had this number before, and would be closed.
                    _ => keep_open(number),
                }
            })
        };
        let mut command = Command::new(program);
        command
            // Everyone on this computer can read these, so the address is not one of them.
            .arg("--remote-debugging-pipe")
            .arg(profile)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        // SAFETY: only makes system calls, which are allowed after a fork.
        unsafe { command.pre_exec(connect) };
        Ok(Browser {
            // The copy of the other end that this program has goes with `command`.
            // Otherwise the end of the browser would not show.
            process: command.spawn()?,
            connection: BufReader::with_capacity(1 << 16, connection),
            unfinished: Vec::new(),
            received: 0,
            commands: 0,
            time_limit,
            end: Instant::now() + time_limit,
            tab: Tab::default(),
        })
    }

    /// Opens an empty tab and asks for its events.
    fn prepare(&mut self) -> anyhow::Result<()> {
        // Nobody would ever look at a file.
        let deny = json!({"behavior": "deny"});
        self.ask("Browser.setDownloadBehavior", deny)?;
        let target = self.ask("Target.createTarget", json!({"url": "about:blank"}))?;
        let target = target.target_id;
        let attach = json!({"targetId": target, "flatten": true});
        let session = self.ask("Target.attachToTarget", attach)?.session_id;
        self.tab.session = Some(session);
        self.tab.frame = target;
        self.ask("Page.enable", json!({}))?;
        self.ask("Network.enable", json!({}))?;
        Ok(())
    }

    fn open(&mut self, asked: &Address) -> anyhow::Result<Opened> {
        let url = json!({"url": asked.to_string()});
        let outcome = self.ask("Page.navigate", url)?;
        if outcome.is_download || outcome.error_text.is_some() {
            let tab = &mut self.tab;
            // The events about it have come before this.
            let document = tab.next.take().or(tab.shown.take());
            let mut document = document.unwrap_or_else(|| Document {
                address: asked.to_string(),
                ..Document::default()
            });
            document.problem = outcome.error_text.filter(|_| !outcome.is_download);
            return document.opened(asked, outcome.is_download, String::new());
        }
        loop {
            self.wait_until_ready()?;
            let shown = self.tab.shown.as_ref().context(FAILED)?;
            if !shown.is_page() {
                return shown.opened(asked, false, String::new());
            }
            let loader = shown.loader.clone();
            let html = self.html()?;
            let shown = self.tab.shown.as_ref().context(FAILED)?;
            match html {
                Some(html) if shown.loader == loader => {
                    ensure!(
                        html.len() as u64 <= MAX_BYTES,
                        "{TOO_LARGE} {USE_A_COMMAND}"
                    );
                    return shown.opened(asked, false, html);
                }
                // The event about another page comes soon.
                None if shown.loader == loader => self.wait_for_event(self.end)?,
                // Another page has taken its place.
                _ => true,
            };
        }
    }

    /// Gives the scripts of the page their time. If it does not come to an end with them,
    /// what it has must do.
    fn wait_until_ready(&mut self) -> anyhow::Result<()> {
        while !self.tab.is_ready() {
            let end = self.end_of_waiting();
            // Before `now`, so that a step which is due at once is not a little later.
            let next = self.tab.next_step();
            let now = Instant::now();
            if now >= end {
                ensure!(self.tab.shown.is_some(), self.late());
                if !self.tab.is_led_on() {
                    break;
                }
                self.stop()?;
                continue;
            }
            match next {
                Some(next) if next <= now => self.step()?,
                next => {
                    self.wait_for_event(next.map_or(end, |next| next.min(end)))?;
                }
            }
        }
        Ok(())
    }

    /// When the page that is on its way is given up, or the one that is shown must do.
    fn end_of_waiting(&self) -> Instant {
        if self.tab.shown.is_none() {
            return self.end;
        }
        // Later, there would be no time to ask for the page.
        let last = self.end - self.time_limit / 6;
        self.tab.end().map_or(last, |end| last.min(end))
    }

    /// Makes the browser go on with the page that it shows, without another one. This also
    /// ends everything else that the page waits for.
    fn stop(&mut self) -> anyhow::Result<()> {
        self.send("Page.stopLoading", json!({}))?;
        self.tab.give_up_next();
        Ok(())
    }

    /// Lets the clock of the page go on a little. The browser goes from one thing that a
    /// script has planned to the next one, without waiting in between.
    fn step(&mut self) -> anyhow::Result<()> {
        self.tab.clock.begin(self.tab.is_quiet());
        let step = json!({
            "policy": "advance",
            "budget": STEP,
            // Otherwise a script that always has something to do at once would stop it.
            "maxVirtualTimeTaskStarvationCount": 9999,
        });
        self.send("Emulation.setVirtualTimePolicy", step)?;
        Ok(())
    }

    /// The page as it is now. `None` if there is another one meanwhile.
    fn html(&mut self) -> anyhow::Result<Option<String>> {
        // Not by a script, because a page can change what scripts see.
        let document = self.call("DOM.getDocument", json!({"depth": 0}))?;
        let Some(Outcome { root, .. }) = document else {
            return Ok(None);
        };
        let html = self.call("DOM.getOuterHTML", json!({"nodeId": root.node_id}))?;
        Ok(html.map(|outcome| outcome.outer_html.0))
    }

    /// The result of a command that has to succeed.
    fn ask(&mut self, method: &str, params: impl Serialize) -> anyhow::Result<Outcome> {
        self.call(method, params)?.context(FAILED)
    }

    /// Gives a command and waits for its result. `None` if it failed.
    fn call(&mut self, method: &str, params: impl Serialize) -> anyhow::Result<Option<Outcome>> {
        let id = self.send(method, params)?;
        loop {
            // While another page is on its way, the browser does not even give the text of
            // the one that it shows.
            let can_stop = self.tab.shown.is_some() && self.tab.is_led_on();
            let end = if can_stop {
                self.end_of_waiting()
            } else {
                self.end
            };
            let Some(message) = self.receive(end)? else {
                ensure!(can_stop, self.late());
                self.stop()?;
                continue;
            };
            if message.id == Some(id) {
                return Ok(message.result);
            }
            self.learn(message)?;
        }
    }

    /// Whether an event came until then.
    fn wait_for_event(&mut self, until: Instant) -> anyhow::Result<bool> {
        match self.receive(until)? {
            Some(message) => self.learn(message).map(|()| true),
            None => Ok(false),
        }
    }

    fn learn(&mut self, message: Message) -> anyhow::Result<()> {
        // The others are about the browser itself.
        if message.session_id != self.tab.session {
            return Ok(());
        }
        match &*message.method {
            // The page stands still until it is closed. "No" is the careful answer, but
            // leaving a page is what this is for.
            "Page.javascriptDialogOpening" => {
                let accept = message.params.kind == "beforeunload";
                self.send("Page.handleJavaScriptDialog", json!({"accept": accept}))?;
            }
            "Inspector.targetCrashed" => bail!(FAILED),
            method => {
                self.tab.learn(method, message.params);
                let is_request = method == "Network.requestWillBeSent";
                if is_request && self.tab.is_led_on() && self.tab.documents >= MAX_DOCUMENTS {
                    // So the page stays, and the site is not asked again and again.
                    self.stop()?;
                }
            }
        }
        Ok(())
    }

    /// Sends a command, and returns its number.
    fn send(&mut self, method: &str, params: impl Serialize) -> anyhow::Result<u64> {
        self.commands += 1;
        let mut command = json!({"id": self.commands, "method": method, "params": params});
        // Chrome refuses a `null` there.
        if let Some(session) = &self.tab.session {
            command["sessionId"] = json!(session);
        }
        let mut command = serde_json::to_vec(&command)?;
        command.push(0);
        let mut connection = self.connection.get_ref();
        connection.set_write_timeout(Some(time_until(self.end)))?;
        connection
            .write_all(&command)
            .map_err(|_| anyhow!(FAILED))?;
        Ok(self.commands)
    }

    /// The next message. `None` if none came until then.
    fn receive(&mut self, until: Instant) -> anyhow::Result<Option<Message>> {
        while Instant::now() < until {
            let left = time_until(until);
            self.connection.get_ref().set_read_timeout(Some(left))?;
            let bytes = match self.connection.fill_buf() {
                Ok([]) => bail!(FAILED),
                Ok(bytes) => bytes,
                Err(error) if is_harmless(&error) => continue,
                Err(_) => bail!(FAILED),
            };
            let end = bytes.iter().position(|byte| *byte == 0);
            let used = end.map_or(bytes.len(), |end| end + 1);
            // The rest of a message that is too large is not needed.
            if self.unfinished.len() <= MAX_MESSAGE_BYTES {
                self.unfinished.extend(&bytes[..end.unwrap_or(bytes.len())]);
            }
            self.connection.consume(used);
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
            if end.is_some() {
                let message = serde_json::from_slice(&self.unfinished);
                self.unfinished.clear();
                // Another one is about something that is not needed here.
                if let Ok(message) = message {
                    return Ok(Some(message));
                }
            }
        }
        Ok(None)
    }

    fn late(&self) -> String {
        let seconds = self.time_limit.as_secs();
        format!("The page was not ready in the browser within {seconds} seconds.")
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        // Nobody has asked for its exit code yet. So this number is still its own, and that
        // of its group, also if it has ended.
        let group = -self.process.id().cast_signed();
        // SAFETY: takes no pointers.
        unsafe { libc::kill(group, libc::SIGKILL) };
        // It could have left its group.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Tab {
    fn learn(&mut self, method: &str, event: Event) {
        let is_main_frame = event.frame_id == self.frame;
        let is_document = is_main_frame && event.kind == "Document";
        match method {
            "Network.requestWillBeSent" if is_document => {
                let address = event.request.url;
                match &mut self.next {
                    // It was led on to another address.
                    Some(next) if next.loader == event.loader_id => next.address = address,
                    next => {
                        *next = Some(Document {
                            loader: event.loader_id,
                            address,
                            asked: Some(Instant::now()),
                            ..Document::default()
                        });
                    }
                }
            }
            "Network.responseReceived" if is_document => {
                if let Some(next) = self.next_with(&event.loader_id) {
                    next.response = Some(event.response);
                }
            }
            "Network.responseReceived" if is_main_frame && event.kind == "Script" => {
                self.renewed = self.arrived.map(|_| Instant::now());
            }
            // For a document, both have the same name. This event does not have the other.
            "Network.loadingFailed" => {
                self.receive(&event.request_id);
                if let Some(next) = self.next_with(&event.request_id) {
                    next.problem = Some(event.error_text);
                    if event.canceled {
                        self.give_up_next();
                    }
                }
            }
            "Network.loadingFinished" | "Network.webSocketClosed" => {
                self.receive(&event.request_id);
            }
            "Network.requestWillBeSent" => {
                if event.kind == "Script" {
                    self.keep_script(event.request.url, is_main_frame);
                }
                // The end of what a worker asks for does not show here, and neither does
                // that of its own script. So a page with one is only ready when `PATIENCE`
                // is over. This is accepted.
                if is_main_frame {
                    self.awaited.insert(event.request_id);
                }
            }
            // It can always bring something. So a page that keeps one open is only ready
            // when `PATIENCE` is over, which is accepted. One of a frame does not count, as
            // its requests do not, but only the script that opened it tells whose it is.
            "Network.webSocketCreated" => {
                let calls = event.initiator.stack.call_frames;
                let is_own = calls.iter().find_map(|call| self.scripts.get(&call.url));
                if is_own.is_none_or(|is_own| *is_own) {
                    self.awaited.insert(event.request_id);
                }
            }
            // Only the main frame has this event, and also not if loading was stopped, by a
            // script or because of another page. Then only the other one comes.
            "Page.loadEventFired" => self.has_loaded = true,
            "Page.frameStoppedLoading" if is_main_frame => self.has_loaded = true,
            "Emulation.virtualTimeBudgetExpired" => self.clock.end(self.is_quiet()),
            "Page.frameNavigated" if event.frame.id == self.frame => self.show(event.frame),
            "Page.frameNavigated" => self.keep_script(event.frame.url, false),
            "Page.navigatedWithinDocument" if is_main_frame => {
                if let Some(shown) = &mut self.shown {
                    shown.address = event.url;
                }
            }
            _ => {}
        }
    }

    fn next_with(&mut self, loader: &str) -> Option<&mut Document> {
        self.next.as_mut().filter(|next| next.loader == loader)
    }

    /// Another page does not come. For the one that is shown, the time until now does not
    /// count, because it had to stand still.
    fn give_up_next(&mut self) {
        let Some(next) = self.next.as_mut().filter(|next| !next.is_given_up) else {
            return;
        };
        next.is_given_up = true;
        let time = next.asked.map_or(Duration::ZERO, |asked| asked.elapsed());
        for start in [&mut self.arrived, &mut self.renewed].into_iter().flatten() {
            *start += time.min(start.elapsed());
        }
    }

    fn keep_script(&mut self, address: String, is_own: bool) {
        *self.scripts.entry(address).or_default() |= is_own;
    }

    /// Something that `shown` has asked for is there, or will never be.
    fn receive(&mut self, request: &str) {
        self.awaited.remove(request);
        if self
            .shown
            .as_ref()
            .is_some_and(|shown| shown.loader == request)
        {
            self.arrived = Some(Instant::now());
            self.renewed = self.arrived;
        }
    }

    fn show(&mut self, frame: Frame) {
        self.scripts = HashMap::from([(frame.url.clone(), true)]);
        let next = self.next.take_if(|next| next.loader == frame.loader_id);
        let mut document = next.unwrap_or_default();
        document.loader = frame.loader_id;
        match frame.unreachable_url {
            Some(url) => {
                document.address = url;
                document.problem.get_or_insert_default();
            }
            None => document.address = frame.url + &frame.url_fragment,
        }
        self.awaited.clear();
        self.shown = Some(document);
        self.documents += 1;
        self.arrived = None;
        self.renewed = None;
        self.has_loaded = false;
        self.clock = Clock::default();
    }

    /// Another page can be on its way then. The browser only answers when it is there, or
    /// will not come.
    fn is_ready(&self) -> bool {
        let is_done = self.clock.time >= TIME_FOR_SCRIPTS;
        // Nothing more is needed of what is not a page.
        let is_done = |shown: &Document| is_done || !shown.is_page();
        self.shown.as_ref().is_some_and(is_done)
    }

    /// Whether `shown` waits for nothing.
    fn is_quiet(&self) -> bool {
        self.has_loaded && self.awaited.is_empty()
    }

    /// When the page that is on its way must be there, or else when `shown` must do. `None`
    /// if only the time for everything says so.
    fn end(&self) -> Option<Instant> {
        if let Some(next) = self.next.as_ref().filter(|next| !next.is_given_up) {
            return next.asked.map(|asked| asked + MAX_PATIENCE);
        }
        let (arrived, renewed) = (self.arrived?, self.renewed?);
        Some((arrived + MAX_PATIENCE).min(renewed + PATIENCE))
    }

    /// When the clock of `shown` goes on. `None` if something else must come first. This can
    /// be the next page: until it is there, the browser does nothing for this one.
    ///
    /// While the page waits for a site, its clock is not faster than ours. Otherwise it
    /// would take the site for one that does not answer.
    fn next_step(&self) -> Option<Instant> {
        if self.shown.is_none() || self.clock.is_going || self.is_led_on() {
            return None;
        }
        let step = Duration::from_millis(STEP);
        let step = if self.is_quiet() { step / HASTE } else { step };
        Some(
            self.clock
                .began
                .map_or_else(Instant::now, |began| began + step),
        )
    }

    /// Whether another page is on its way.
    fn is_led_on(&self) -> bool {
        self.next.as_ref().is_some_and(|next| !next.is_given_up)
    }
}

impl Clock {
    fn begin(&mut self, is_quiet: bool) {
        self.began = Some(Instant::now());
        self.is_going = true;
        self.was_quiet = is_quiet;
    }

    fn end(&mut self, is_quiet: bool) {
        self.is_going = false;
        // What comes during a step is only used in the next one.
        if is_quiet && self.was_quiet {
            self.time += Duration::from_millis(STEP);
        }
    }
}

impl Document {
    fn is_page(&self) -> bool {
        let is_page = |response: &Response| kind_of(&response.mime_type) != Kind::File;
        // Without an answer, it is from the browser itself, such as `about:blank`.
        self.problem.is_none() && !self.is_refused() && self.response.as_ref().is_some_and(is_page)
    }

    /// Whether this is not from a site, but from our proxy.
    fn is_refused(&self) -> bool {
        let (name, value) = REFUSAL_MARK;
        let headers = self.response.iter().flat_map(|response| &response.headers);
        let mut headers = headers.filter(|(header, _)| header.eq_ignore_ascii_case(name));
        headers.any(|(_, text)| text == value)
    }

    /// What came of it, or an error that is a sentence.
    fn opened(&self, asked: &Address, is_download: bool, html: String) -> anyhow::Result<Opened> {
        let address = Address::parse(&self.address);
        let address = address.map_err(|_| anyhow!(LEADS_NOWHERE))?;
        let site = address.site();
        let is_other_site = site != asked.site();
        let status = self.response.as_ref().map(|response| response.status);
        if self.is_refused() {
            bail!(match status {
                Some(403) => cannot_reach(&site, is_other_site),
                Some(502) => not_found(&site),
                _ => format!("{site} could not be read."),
            });
        }
        // The browser also has a page of its own for an answer that has a status and
        // nothing else.
        if let Some(problem) = &self.problem
            && status.is_none_or(|status| status < 400)
        {
            bail!(match code_of(problem) {
                // The proxy has refused it, or did not find it.
                Some("ERR_TUNNEL_CONNECTION_FAILED") => cannot_reach(&site, is_other_site),
                Some(code) => format!("The browser could not open {site}: {code}."),
                None => format!("The browser could not open {site}."),
            });
        }
        let response = self.response.as_ref().context(FAILED)?;
        let is_file = is_download || kind_of(&response.mime_type) == Kind::File;
        let mut headers = response.headers.iter();
        let size = headers.find(|(name, _)| name.eq_ignore_ascii_case("content-length"));
        Ok(Opened {
            address,
            status: StatusCode::from_u16(response.status).map_err(|_| anyhow!(FAILED))?,
            media_type: response.mime_type.clone(),
            size: size.and_then(|(_, size)| size.parse().ok()),
            html: (!is_file).then_some(html),
        })
    }
}

/// The code in an error of the browser, such as `net::ERR_ABORTED`. Only what has this
/// form gets into a sentence.
fn code_of(problem: &str) -> Option<&str> {
    let code = problem.strip_prefix("net::")?;
    let name = code.strip_prefix("ERR_")?;
    let is_usual = |byte: u8| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_';
    (!name.is_empty() && name.bytes().all(is_usual)).then_some(code)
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

/// A folder for the files of a browser, in which nothing is yet.
fn new_folder(home: &Path) -> io::Result<PathBuf> {
    let mut number = 0;
    loop {
        let folder = home.join(format!("browser-{number}"));
        match fs::create_dir(&folder) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => number += 1,
            created => return created.map(|()| folder),
        }
    }
}
