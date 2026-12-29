//! Opens a page in a browser, which runs its scripts.
//!
//! The browser is steered over the Chrome DevTools Protocol: messages of JSON, see
//! `connection`. A page is text of strangers, so nothing that it says about itself counts
//! here. Where it is from, its status and why it could not be opened only come from the
//! events of the browser.
//!
//! Obscura speaks the same protocol, with these differences:
//!
//! - It has no clock of the page, so its scripts only get real time.
//! - It tells what a page asks for when that is there, and before only to somebody who then
//!   has to allow each request (`Fetch.enable`).
//! - It tells of a new page before its answer, and can tell what that page asks for even
//!   before the page.
//! - If a page leads on to one that cannot be opened, it goes on showing the old one.
//! - It does not tell how an address leads on to another one, only the last one.
//! - A file is a page of text for it.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind};
use std::mem;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure};
use serde::de::{Deserializer, Error, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::json;
use ureq::http::StatusCode;

use super::address::Address;
use super::connection::Connection;
use super::{
    Kind, LEADS_NOWHERE, MAX_BYTES, MAX_REDIRECTS, TOO_LARGE, USE_A_COMMAND, cannot_reach,
    has_time_for_second, kind_of, not_found, split_type,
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
/// In Obscura, a page is done when it has waited for nothing for so long. One with almost no
/// text may only begin later, and is looked at again after the same time.
const QUIET: Duration = Duration::from_millis(500);
/// Until Obscura tells why it could not open something, or shows what it has.
const TIME_FOR_REASON: Duration = Duration::from_secs(1);
/// Until Obscura listens, and then until it has opened an empty page.
const TIME_TO_START: Duration = Duration::from_secs(5);

/// Until nobody writes to the program any more.
const TIME_TO_CLOSE: Duration = Duration::from_secs(2);

const FAILED: &str = "The browser failed on this page.";
const NOT_STARTED: &str = "The browser could not be started.";

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Engine {
    /// Or Chromium.
    #[default]
    Chrome,
    Obscura,
}

/// An error of the browser, and not of the page, so another browser may do better. It is a
/// sentence.
#[derive(Debug)]
pub(super) struct Broken(String);

impl fmt::Display for Broken {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for Broken {}

pub(super) fn failed() -> Broken {
    Broken(FAILED.to_owned())
}

/// What an address led to.
pub(super) struct Opened {
    pub address: Address,
    pub status: StatusCode,
    pub media_type: String,
    pub size: Option<u64>,
    /// `None` if it is not a page but a file.
    pub html: Option<String>,
    /// Whether nobody has said that it is a page.
    pub is_untyped: bool,
}

/// Opens an address in the browser that `program` starts. Whatever that has started ends
/// with it. An error is a sentence of this program, without any text of the page.
///
/// `has_second` is whether another browser may try after this one. Otherwise, or if there is no
/// time for that any more, a page in Obscura of which `has_enough` says no gets the time in
/// which the scripts of a page in Chrome may begin.
pub(super) fn open(
    engine: Engine,
    program: &Path,
    home: &Path,
    address: &Address,
    time_limit: Duration,
    has_enough: &dyn Fn(&str) -> bool,
    has_second: bool,
) -> anyhow::Result<Opened> {
    let not_started = |_| Broken(NOT_STARTED.to_owned());
    let browser = Browser::start(engine, program, home, time_limit);
    let mut browser = browser.map_err(not_started)?;
    browser.has_second = has_second;
    browser.prepare().map_err(not_started)?;
    browser.open(address, has_enough)
}

struct Browser {
    /// Only so that it ends.
    _process: Process,
    connection: Connection,
    /// How many commands were sent. This is also the number of the last one.
    commands: u64,
    time_limit: Duration,
    end: Instant,
    has_second: bool,
    tab: Tab,
}

/// A browser with everything that it has started.
struct Process(Child);

/// What Obscura writes to a file as soon as it listens.
#[derive(Deserialize)]
struct Ready {
    port: u16,
    websocket_path: String,
}

/// The place of the page in the browser, and what the browser has told about it.
#[derive(Default)]
struct Tab {
    engine: Engine,
    /// `None` until there is one.
    session: Option<String>,
    /// The main frame. The others are parts of the page, such as advertisements.
    frame: String,
    shown: Option<Document>,
    /// What is on its way to take the place of `shown`.
    next: Option<Document>,
    /// How many were shown. For Obscura, how many were asked for: it does not tell of one
    /// whose script leads on at once.
    documents: usize,
    /// When Obscura had the first document. It only shows it once no script or style sheet
    /// that comes before the text is on its way.
    came: Option<Instant>,
    /// When all of `shown` was there.
    arrived: Option<Instant>,
    /// The same, or when the last of its scripts came after that.
    renewed: Option<Instant>,
    /// Whether everything is there that `shown` needs from the start, also its frames, or
    /// will never be.
    has_loaded: bool,
    /// What `shown` has asked for and is not there yet. In Obscura, `next` as well.
    awaited: HashSet<String>,
    /// Since when `shown` has waited for nothing. Only for Obscura.
    quiet: Option<Instant>,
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
    /// In `Fetch.requestPaused`, what `request_id` is in all others.
    network_id: String,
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
    /// Whether `mime_type` is only a guess.
    #[serde(skip)]
    is_untyped: bool,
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
    fn start(
        engine: Engine,
        program: &Path,
        home: &Path,
        time_limit: Duration,
    ) -> anyhow::Result<Browser> {
        let end = Instant::now() + time_limit;
        let folder = new_folder(home)?;
        let (process, connection) = match engine {
            Engine::Chrome => Browser::start_chrome(program, &folder)?,
            Engine::Obscura => Browser::start_obscura(program, &folder, end)?,
        };
        Ok(Browser {
            _process: process,
            connection,
            commands: 0,
            time_limit,
            end,
            has_second: false,
            tab: Tab {
                engine,
                ..Tab::default()
            },
        })
    }

    /// It takes commands over two open files.
    fn start_chrome(program: &Path, folder: &Path) -> anyhow::Result<(Process, Connection)> {
        let mut profile = OsString::from("--user-data-dir=");
        profile.push(folder);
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
        // The copy of the other end that this program has goes with `command`. Otherwise the
        // end of the browser would not show.
        Ok((Process::start(&mut command)?, Connection::pipe(connection)))
    }

    /// It only takes commands over a port of this computer. In the sandbox, nobody else can
    /// reach it, and Obscura does not let a page do so.
    fn start_obscura(
        program: &Path,
        folder: &Path,
        end: Instant,
    ) -> anyhow::Result<(Process, Connection)> {
        let file = folder.join("ready");
        let mut command = Command::new(program);
        command
            .args(["serve", "--host", "127.0.0.1", "--port", "0", "--quiet"])
            .arg("--ready-file")
            .arg(&file)
            // For what it may want to keep.
            .env("HOME", folder)
            .current_dir(folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let process = Process::start(&mut command)?;
        let end = end.min(Instant::now() + TIME_TO_START);
        let ready: Ready = loop {
            // It may be written only in part.
            let ready = fs::read(&file).ok();
            if let Some(ready) = ready.and_then(|ready| serde_json::from_slice(&ready).ok()) {
                break ready;
            }
            ensure!(Instant::now() < end && !process.has_ended(), NOT_STARTED);
            thread::sleep(Duration::from_millis(5));
        };
        let path = ready.websocket_path;
        ensure!(
            path.starts_with('/') && path.bytes().all(|byte| byte.is_ascii_graphic()),
            NOT_STARTED
        );
        Ok((process, Connection::web_socket(ready.port, &path, end)?))
    }

    /// Opens an empty tab and asks for its events.
    fn prepare(&mut self) -> anyhow::Result<()> {
        let end = self.end;
        if self.tab.engine == Engine::Obscura {
            // So that there is time for a second try.
            self.end = end.min(Instant::now() + TIME_TO_START);
        }
        // Nobody would ever look at a file.
        let deny = json!({"behavior": "deny"});
        self.ask("Browser.setDownloadBehavior", deny)?;
        let target = self.ask("Target.createTarget", json!({"url": "about:blank"}))?;
        let target = target.target_id;
        let attach = json!({"targetId": target, "flatten": true});
        let session = self.ask("Target.attachToTarget", attach)?.session_id;
        self.tab.session = Some(session);
        self.ask("Page.enable", json!({}))?;
        self.ask("Network.enable", json!({}))?;
        if self.tab.engine == Engine::Obscura {
            // Only then it tells of a request before it is over. Each one waits for an answer,
            // see `learn`. Where it may go is up to the proxy.
            let all = json!({"patterns": [{"urlPattern": "*"}]});
            self.ask("Fetch.enable", all)?;
        }
        // Not before, because Obscura has told of the empty page by now.
        self.tab.frame = target;
        self.end = end;
        Ok(())
    }

    fn open(
        &mut self,
        asked: &Address,
        has_enough: &dyn Fn(&str) -> bool,
    ) -> anyhow::Result<Opened> {
        let engine = self.tab.engine;
        let url = json!({"url": asked.to_string()});
        let Some(outcome) = self.call("Page.navigate", url)? else {
            return self.why_not()?.opened(engine, asked, false, String::new());
        };
        if outcome.is_download || outcome.error_text.is_some() {
            let tab = &mut self.tab;
            // The events about it have come before this.
            let document = tab.next.take().or(tab.shown.take());
            let mut document = document.unwrap_or_else(|| Document {
                address: asked.to_string(),
                ..Document::default()
            });
            document.problem = outcome.error_text.filter(|_| !outcome.is_download);
            return document.opened(engine, asked, outcome.is_download, String::new());
        }
        if engine == Engine::Obscura {
            self.tab.came = Some(Instant::now());
        }
        let mut few = None;
        loop {
            self.wait_until_ready()?;
            let shown = self.tab.shown.as_ref().ok_or_else(failed)?;
            if !shown.is_page() {
                return shown.opened(engine, asked, false, String::new());
            }
            let loader = shown.loader.clone();
            let html = self.html()?;
            let shown = self.tab.shown.as_ref().ok_or_else(failed)?;
            match html {
                Some(html) if shown.loader == loader => {
                    ensure!(
                        html.len() as u64 <= MAX_BYTES,
                        "{TOO_LARGE} {USE_A_COMMAND}"
                    );
                    if self.is_last()
                        && let Some(later) = self.next_look()
                        && (few.as_ref() == Some(&html) || !has_enough(&html))
                    {
                        few = Some(html);
                        while Instant::now() < later {
                            self.wait_for_event(later)?;
                        }
                        continue;
                    }
                    return shown.opened(engine, asked, false, html);
                }
                // The event about another page comes soon.
                None if shown.loader == loader => self.wait_for_event(self.end)?,
                // Another page has taken its place.
                _ => true,
            };
        }
    }

    /// The document that could not be opened. Obscura only says that it failed, and tells why
    /// in an event soon after.
    fn why_not(&mut self) -> anyhow::Result<&Document> {
        let is_told = |browser: &Browser| {
            let shown = browser.tab.shown.as_ref();
            shown.is_some_and(|shown| shown.problem.is_some())
        };
        let end = self.end.min(Instant::now() + TIME_FOR_REASON);
        while self.tab.engine == Engine::Obscura && !is_told(self) && self.wait_for_event(end)? {}
        if !is_told(self) {
            // Obscura gives up by itself after the same time.
            ensure!(Instant::now() < self.end, self.late());
            bail!(failed());
        }
        Ok(self.tab.shown.as_ref().ok_or_else(failed)?)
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
                if self.tab.shown.is_none() {
                    self.show_now()?;
                    continue;
                }
                if !self.tab.is_led_on() {
                    if self.tab.has_come() || now >= self.end {
                        break;
                    }
                    self.wait_for_event(self.end)?;
                    continue;
                }
                self.stop()?;
                continue;
            }
            match next {
                Some(next) if next <= now => match self.tab.engine {
                    Engine::Chrome => self.step()?,
                    // It is ready by now.
                    Engine::Obscura => {}
                },
                next => {
                    self.wait_for_event(next.map_or(end, |next| next.min(end)))?;
                }
            }
        }
        Ok(())
    }

    /// Makes Obscura show the page that it has, without the scripts that have not run yet.
    fn show_now(&mut self) -> anyhow::Result<()> {
        ensure!(self.tab.came.is_some(), self.late());
        self.stop()?;
        let stopped = Instant::now();
        while self.tab.shown.is_none() {
            // It cannot while a script is busy. That can end, but Chrome needs time, too.
            let is_last = self.is_last();
            let end = match is_last {
                true => self.end,
                false => stopped + TIME_FOR_REASON,
            };
            if Instant::now() >= end {
                ensure!(!is_last, self.late());
                bail!(failed());
            }
            self.wait_for_event(end)?;
        }
        Ok(())
    }

    /// Whether no other browser tries after this one. This changes with the time: see
    /// `has_time_for_second`. This one also needs a moment to end.
    fn is_last(&self) -> bool {
        let left = self.end.saturating_duration_since(Instant::now());
        !self.has_second || !has_time_for_second(left.saturating_sub(QUIET), self.time_limit)
    }

    /// When a page with almost no text is looked at again. `None` if it must do. Chrome never
    /// needs it: the clock of its page has shown everything by then.
    fn next_look(&self) -> Option<Instant> {
        let arrived = self.tab.arrived?;
        let end = self.end_of_waiting().min(arrived + TIME_FOR_SCRIPTS);
        let now = Instant::now();
        (self.tab.engine == Engine::Obscura && now < end).then(|| end.min(now + QUIET))
    }

    /// When the page that is on its way is given up, or the one that is shown must do.
    fn end_of_waiting(&self) -> Instant {
        // Later, there would be no time to ask for the page.
        let last = self.end - self.time_limit / 6;
        if self.tab.shown.is_none() && self.tab.documents <= 1 {
            // Scripts may only be slow, and Obscura does not tell of all of them. If the page
            // would be lost otherwise, they get more time.
            let patience = if self.is_last() {
                MAX_PATIENCE
            } else {
                PATIENCE
            };
            return self
                .tab
                .came
                .map_or(self.end, |came| last.min(came + patience));
        }
        // Another one than the first counts as below, also if the first was never shown.
        match self.tab.end() {
            Some(end) => last.min(end),
            None if self.tab.shown.is_some() => last,
            None => self.end,
        }
    }

    /// Makes the browser go on with the page that it shows, without another one. This also
    /// ends everything else that the page waits for.
    fn stop(&mut self) -> anyhow::Result<()> {
        self.send("Page.stopLoading", json!({}))?;
        self.tab.give_up_next();
        if self.tab.engine == Engine::Obscura {
            // It does not tell of what ends like this.
            self.tab.awaited.clear();
        }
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
        Ok(self.call(method, params)?.ok_or_else(failed)?)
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
            "Inspector.targetCrashed" => bail!(failed()),
            "Fetch.requestPaused" => {
                let request = message.params;
                let id = json!(request.request_id);
                match self.tab.is_given_up(&request.network_id) {
                    true => {
                        let refuse = json!({"requestId": id, "errorReason": "Aborted"});
                        self.send("Fetch.failRequest", refuse)?;
                    }
                    false => {
                        self.send("Fetch.continueRequest", json!({"requestId": id}))?;
                    }
                }
            }
            method => {
                self.tab.learn(method, message.params);
                let is_request = method == "Network.requestWillBeSent";
                if is_request && self.tab.is_led_on_too_often() {
                    // So the page stays, and the site is not asked again and again.
                    match self.tab.engine {
                        Engine::Chrome => self.stop()?,
                        // It has not sent the request yet, and is told so when it asks.
                        Engine::Obscura => self.tab.give_up_next(),
                    }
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
        self.connection
            .send(serde_json::to_vec(&command)?, self.end)?;
        Ok(self.commands)
    }

    /// The next message. `None` if none came until then.
    fn receive(&mut self, until: Instant) -> anyhow::Result<Option<Message>> {
        while let Some(message) = self.connection.receive(until)? {
            // Another one is about something that is not needed here.
            if let Ok(message) = serde_json::from_slice(&message) {
                return Ok(Some(message));
            }
        }
        Ok(None)
    }

    fn late(&self) -> String {
        let seconds = self.time_limit.as_secs();
        format!("The page was not ready in the browser within {seconds} seconds.")
    }
}

impl Process {
    /// Nothing can start a file that is open for writing. The app has only just written this
    /// one, and what it starts at the same moment can hold it open for an instant.
    fn start(command: &mut Command) -> io::Result<Process> {
        let end = Instant::now() + TIME_TO_CLOSE;
        loop {
            match command.spawn() {
                Err(error)
                    if error.kind() == ErrorKind::ExecutableFileBusy && Instant::now() < end =>
                {
                    thread::sleep(Duration::from_millis(5));
                }
                started => return started.map(Process),
            }
        }
    }

    /// Whether it is over, without asking for its exit code, see `drop`.
    fn has_ended(&self) -> bool {
        // SAFETY: zeros are a value of it.
        let mut about: libc::siginfo_t = unsafe { mem::zeroed() };
        let how = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        // SAFETY: `about` lives for as long as the call.
        let result = unsafe { libc::waitid(libc::P_PID, self.0.id(), &mut about, how) };
        // SAFETY: the call has filled it, or left the zeros.
        result != 0 || unsafe { about.si_pid() } != 0
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Nobody has asked for its exit code yet. So this number is still its own, and that
        // of its group, also if it has ended.
        let group = -self.0.id().cast_signed();
        // SAFETY: takes no pointers.
        unsafe { libc::kill(group, libc::SIGKILL) };
        // It could have left its group.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Tab {
    fn learn(&mut self, method: &str, event: Event) {
        let is_main_frame = event.frame_id == self.frame;
        // In Obscura, that of a frame has the main frame, too, but another name.
        let is_document =
            is_main_frame && event.kind == "Document" && event.request_id == event.loader_id;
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
                        if self.engine == Engine::Obscura {
                            self.documents += 1;
                            // From now on, it is what the next page asks for.
                            self.awaited.clear();
                        }
                    }
                }
            }
            "Network.responseReceived" if is_document => {
                // In Obscura, it is shown by now.
                let documents = [&mut self.next, &mut self.shown].into_iter().flatten();
                let mut documents = documents.filter(|it| it.loader == event.loader_id);
                if let Some(document) = documents.next() {
                    let mut response = event.response;
                    if self.engine == Engine::Obscura {
                        // It hands on what the site has written, and takes what has no type
                        // for a page.
                        let (media_type, _) = split_type(&response.mime_type);
                        response.is_untyped = media_type.is_empty();
                        response.mime_type = match response.is_untyped {
                            true => "text/html".to_owned(),
                            false => media_type,
                        };
                    }
                    document.response = Some(response);
                }
            }
            "Network.responseReceived" if is_main_frame && event.kind == "Script" => {
                self.renewed = self.arrived.map(|_| Instant::now());
            }
            // For a document, both have the same name. This event does not have the other.
            "Network.loadingFailed" => {
                self.receive(&event.request_id);
                let engine = self.engine;
                if let Some(next) = self.next_with(&event.request_id) {
                    // Obscura can add free words to the code.
                    let problem = event.error_text;
                    let problem = match problem.split_once(": ") {
                        Some((code, _)) if engine == Engine::Obscura => code.to_owned(),
                        _ => problem,
                    };
                    next.problem = Some(problem);
                    if event.canceled {
                        self.give_up_next();
                    } else if engine == Engine::Obscura {
                        // No page about it comes.
                        self.shown = self.next.take();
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
        match self.is_quiet() {
            true => _ = self.quiet.get_or_insert_with(Instant::now),
            false => self.quiet = None,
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
        self.quiet = None;
    }

    fn is_given_up(&self, request: &str) -> bool {
        let next = self.next.as_ref().filter(|next| next.is_given_up);
        next.is_some_and(|next| next.loader == request)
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
        self.shown = Some(document);
        if self.engine == Engine::Chrome {
            self.awaited.clear();
            self.documents += 1;
        }
        self.arrived = None;
        self.renewed = None;
        self.has_loaded = false;
        self.clock = Clock::default();
    }

    /// Another page can be on its way then. The browser only answers when it is there, or
    /// will not come.
    fn is_ready(&self) -> bool {
        if self.engine == Engine::Obscura {
            return self.is_ready_in_obscura();
        }
        let is_done = self.clock.time >= TIME_FOR_SCRIPTS;
        // Nothing more is needed of what is not a page.
        let is_done = |shown: &Document| is_done || !shown.is_page();
        self.shown.as_ref().is_some_and(is_done)
    }

    /// Whether the answer for `shown` is there, too. Only Obscura shows a page before that.
    fn has_come(&self) -> bool {
        let is_known = self.shown.as_ref().is_some_and(Document::is_known);
        self.engine == Engine::Chrome || is_known
    }

    fn is_ready_in_obscura(&self) -> bool {
        let is_quiet = self.quiet.is_some_and(|quiet| quiet.elapsed() >= QUIET);
        self.shown.as_ref().is_some_and(|shown| {
            // Nothing more is needed of what is not a page.
            shown.is_known() && (!shown.is_page() || is_quiet && !self.is_led_on())
        })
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

    /// When the clock of `shown` goes on, or when it is ready in Obscura if nothing comes
    /// before that. `None` if something else must come first. This can be the next page:
    /// until it is there, the browser does nothing for this one.
    ///
    /// While the page waits for a site, its clock is not faster than ours. Otherwise it
    /// would take the site for one that does not answer.
    fn next_step(&self) -> Option<Instant> {
        let shown = self.shown.as_ref()?;
        if self.clock.is_going || self.is_led_on() {
            return None;
        }
        if self.engine == Engine::Obscura {
            let quiet = self.quiet.filter(|_| shown.is_known());
            return quiet.map(|quiet| quiet + QUIET);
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

    fn is_led_on_too_often(&self) -> bool {
        self.is_led_on()
            && match self.engine {
                Engine::Chrome => self.documents >= MAX_DOCUMENTS,
                Engine::Obscura => self.documents > MAX_DOCUMENTS,
            }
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

    /// Whether everything is known that decides about it. In Obscura, a page is shown before
    /// its answer is known. One that is not from a site never has one.
    fn is_known(&self) -> bool {
        self.problem.is_some() || self.response.is_some() || Address::parse(&self.address).is_err()
    }

    /// Whether this is not from a site, but from our proxy.
    fn is_refused(&self) -> bool {
        let (name, value) = REFUSAL_MARK;
        let headers = self.response.iter().flat_map(|response| &response.headers);
        let mut headers = headers.filter(|(header, _)| header.eq_ignore_ascii_case(name));
        headers.any(|(_, text)| text == value)
    }

    /// What came of it, or an error that is a sentence.
    fn opened(
        &self,
        engine: Engine,
        asked: &Address,
        is_download: bool,
        html: String,
    ) -> anyhow::Result<Opened> {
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
            let sentence = match code_of(problem) {
                // The proxy has refused it, or did not find it.
                Some("ERR_TUNNEL_CONNECTION_FAILED") => {
                    bail!(cannot_reach(&site, is_other_site));
                }
                // This is all that Obscura says then, and also about a site to which this one
                // leads. More is only in free words, which are not for a sentence.
                Some(code @ "ERR_FAILED") if engine == Engine::Obscura => format!(
                    "The browser could not open {site}: {code}. It may be too large, or lead to \
                     a site that this agent cannot reach."
                ),
                Some(code) => format!("The browser could not open {site}: {code}."),
                None => format!("The browser could not open {site}."),
            };
            bail!(Broken(sentence));
        }
        let response = self.response.as_ref().ok_or_else(failed)?;
        let is_file = is_download || kind_of(&response.mime_type) == Kind::File;
        let mut headers = response.headers.iter();
        let size = headers.find(|(name, _)| name.eq_ignore_ascii_case("content-length"));
        Ok(Opened {
            address,
            status: StatusCode::from_u16(response.status).map_err(|_| failed())?,
            media_type: response.mime_type.clone(),
            size: size.and_then(|(_, size)| size.parse().ok()),
            html: (!is_file).then_some(html),
            is_untyped: response.is_untyped,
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
