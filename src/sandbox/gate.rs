//! Decides where a sandbox may connect to.
//!
//! What asks is not trusted, and neither is the name service: a name of the
//! internet can lead to this computer or to the local network. So the addresses
//! are checked too, and the connection goes to the ones that were checked.

use std::collections::HashMap;
use std::fmt;
use std::future::ready;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, join_all};
use serde::{Deserialize, Serialize};
use tokio::net::{TcpStream, lookup_host};
use tokio::sync::Semaphore;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_util::sync::CancellationToken;

use super::addresses::{may_reach, own_networks};
use crate::access::{Site, with_port};

/// How many targets a gate remembers. With so many, some may be missing.
pub const MAX_VISITS: usize = 50;
const CONNECT_TIME_LIMIT: Duration = Duration::from_secs(10);
/// How long a connection waits for the names of the app. A name service without an answer
/// takes 10 seconds and more to say so.
const APP_LOOKUP_TIME: Duration = Duration::from_secs(2);
const MAX_LOG_LINES: usize = 20;
/// Longer addresses are not shown in the log. A Claude token is longer.
const MAX_SHOWN_BYTES: usize = 100;
const MAX_NAME_BYTES: usize = 253;
/// Between two dots.
const MAX_PART_BYTES: usize = 63;
const MAIL_PORT: u16 = 25;
/// What the operator sees instead of an address that is not shown.
const UNUSUAL: &str = "an unusual address";

/// Lookups for all sandboxes at the same time. Each one takes one of the 512 threads
/// that the database uses too, and a name service that does not answer holds it for
/// long.
static LOOKUPS: Semaphore = Semaphore::const_new(MAX_LOOKUPS as usize);
const MAX_LOOKUPS: u32 = 256;

/// For all gates of the program, because each one lives only for a short time.
static APP_ADDRESSES: LazyLock<Arc<AppAddresses>> = LazyLock::new(Arc::default);

/// Where a sandbox may connect to.
pub enum Reach {
    /// To these `host:port` targets, whatever their addresses are. For Claude
    /// Code.
    Exactly(Vec<String>),
    /// To the public addresses of these sites.
    Sites(Vec<Site>),
    /// To every public address.
    Public,
}

/// A target that a sandbox asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Visit {
    /// Such as `example.com`, or `example.com:22` if the port is not one of the
    /// two of the web.
    pub target: String,
    /// Why it was never reached, in words that fit after the name of a site.
    pub refused: Option<String>,
}

/// The addresses of the names under which the app can be reached.
///
/// A lookup can fail, wholly or for one kind of address only, and a program in a
/// sandbox may be able to bring that about. So an address stays here once it was
/// found, until the program ends.
#[derive(Default)]
struct AppAddresses(Mutex<HashMap<String, AppName>>);

#[derive(Default)]
struct AppName {
    addresses: Vec<IpAddr>,
    /// Whether a lookup has ended. Before that, nobody can say that it has no addresses.
    was_looked_up: bool,
    /// The last lookup, which may still be running.
    lookup: Option<Running>,
}

#[derive(Clone)]
struct Running {
    since: Instant,
    /// Cancelled at its end.
    ended: CancellationToken,
}

impl AppAddresses {
    /// Looks up a name and learns its addresses. All that ask at the same time wait for the
    /// same lookup, because one without an answer holds a thread for long.
    ///
    /// Such a lookup is not waited for longer than `APP_LOOKUP_TIME`, and goes on alone.
    /// But the first one always is: until its end, the app knows nothing about the name, and
    /// a connection to one of its addresses would not be noticed.
    async fn look_up(self: &Arc<Self>, name: &str, ask: impl FnOnce() -> Answer<IpAddr>) {
        let Running { since, ended } = self.start(name, ask);
        let in_time = timeout_at(since + APP_LOOKUP_TIME, ended.cancelled()).await;
        let was_looked_up = || self.lock().get(name).is_some_and(|name| name.was_looked_up);
        if in_time.is_err() && !was_looked_up() {
            ended.cancelled().await;
        }
    }

    /// Starts a lookup, unless there is one that is still running.
    fn start(self: &Arc<Self>, name: &str, ask: impl FnOnce() -> Answer<IpAddr>) -> Running {
        let lookup = Running {
            since: Instant::now(),
            ended: CancellationToken::new(),
        };
        {
            let mut names = self.lock();
            let last = &mut names.entry(name.to_owned()).or_default().lookup;
            match last {
                Some(last) if !last.ended.is_cancelled() => return last.clone(),
                _ => *last = Some(lookup.clone()),
            }
        }
        let ends = lookup.ended.clone().drop_guard();
        let (own, name, found) = (self.clone(), name.to_owned(), ask());
        // A task of its own, because a connection may be given up before it has an answer.
        tokio::spawn(async move {
            let _ends = ends;
            if own.learn(&name, &found.await).is_none() {
                // Not a reason to refuse everything: it may be known on other computers only.
                eprintln!(
                    "{name} from AGENT_MANAGER_ALLOWED_HOSTS is not found, so agents are \
                     refused this name, but not its addresses"
                );
            }
        });
        lookup
    }

    /// Adds what a lookup of a name has found, and returns everything that ever was.
    /// `None` if that is nothing, but only the first time.
    fn learn(&self, name: &str, found: &[IpAddr]) -> Option<Vec<IpAddr>> {
        let mut names = self.lock();
        let name = names.entry(name.to_owned()).or_default();
        let is_first = !std::mem::replace(&mut name.was_looked_up, true);
        let known = &mut name.addresses;
        for address in found {
            if !known.contains(address) {
                known.push(*address);
            }
        }
        (!is_first || !known.is_empty()).then(|| known.clone())
    }

    /// Whether this address was ever found for one of these names.
    fn has(&self, names: &[String], address: IpAddr) -> bool {
        let known = self.lock();
        let mut names = names.iter().filter_map(|name| known.get(name));
        names.any(|name| name.addresses.contains(&address))
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, AppName>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the name service will say about a host.
type Answer<T> = BoxFuture<'static, Vec<T>>;
type Lookup = dyn Fn(&str, u16) -> Answer<(SocketAddr, bool)> + Send + Sync;

/// Decides for one sandbox, and remembers what it asked for.
pub struct Gate {
    pub(super) reach: Reach,
    /// Hosts that are refused in every case, and with them their addresses.
    closed_hosts: Vec<String>,
    app_addresses: Arc<AppAddresses>,
    /// Only in tests. See [`Gate::with_lookup`].
    lookup: Option<Box<Lookup>>,
    visits: Mutex<Vec<Visit>>,
    logs_refusals: bool,
    log_lines: AtomicUsize,
}

impl Gate {
    /// `closed_hosts` are the names under which the app can be reached. A port
    /// after a name does not matter: all of them are closed. They do not count
    /// for [`Reach::Exactly`].
    pub fn new(reach: Reach, closed_hosts: Vec<String>) -> Gate {
        let host = |name: &String| {
            let (host, _) = split_port(name);
            // The addresses of an unusual one are closed all the same.
            usual_host(host).unwrap_or_else(|| host.to_owned())
        };
        Gate {
            reach,
            closed_hosts: closed_hosts.iter().map(host).collect(),
            app_addresses: APP_ADDRESSES.clone(),
            lookup: None,
            visits: Mutex::default(),
            logs_refusals: true,
            log_lines: AtomicUsize::new(0),
        }
    }

    /// The same gate, but what it refuses is not in the log. The visits have it as before.
    pub fn without_log(self) -> Gate {
        Gate {
            logs_refusals: false,
            ..self
        }
    }

    /// Looks up the names under which the app can be reached, so that every gate knows
    /// their addresses from its start on, also if a later lookup fails.
    pub async fn learn_closed(closed_hosts: Vec<String>) {
        // The port does not matter.
        let gate = Gate::new(Reach::Public, closed_hosts);
        gate.look_up_app(443).await;
    }

    /// **Only for tests**, which have no internet and whose servers are on this
    /// computer. The program itself uses [`Gate::new`].
    ///
    /// `lookup` stands for the name service and for the check of the addresses. It
    /// gets a host, in lower case and without brackets or a dot at the end, and the
    /// port that was asked for. It gives the addresses to connect to, each with
    /// whether it is allowed. These may have another port. Without any, the name was
    /// not found. All other rules stay as they are. Closed hosts are looked up too,
    /// and what was found for them is only remembered for this gate.
    pub fn with_lookup(
        reach: Reach,
        closed_hosts: Vec<String>,
        lookup: impl Fn(&str, u16) -> Vec<(SocketAddr, bool)> + Send + Sync + 'static,
    ) -> Gate {
        Gate {
            lookup: Some(Box::new(move |host: &str, port| {
                ready(lookup(host, port)).boxed()
            })),
            app_addresses: Arc::default(),
            ..Gate::new(reach, closed_hosts)
        }
    }

    /// **Only for tests**: the same gate, but the lookup that [`Gate::with_lookup`] was given
    /// takes this long to answer.
    pub fn answering_after(self, time: Duration) -> Gate {
        let lookup = self.lookup.map(|lookup| -> Box<Lookup> {
            Box::new(move |host, port| {
                let answer = lookup(host, port);
                sleep(time).then(|()| answer).boxed()
            })
        });
        Gate { lookup, ..self }
    }

    /// What the sandbox asked for up to now, each target once, at most
    /// [`MAX_VISITS`]. One that was reached is only missing if that many were. One without
    /// an answer up to now is there as if the command had ended. Always empty for
    /// [`Reach::Exactly`].
    pub fn visits(&self) -> Vec<Visit> {
        self.lock_visits().clone()
    }

    /// Connects to a target if the rules for sites and public addresses allow it.
    /// `None` is a target that [`Target::parse`] does not understand.
    pub(super) async fn connect(&self, target: Option<&Target>) -> Result<TcpStream, Refused> {
        let name = target.map_or_else(|| UNUSUAL.to_owned(), Target::to_string);
        // Already now. If the command ends before there is an answer, this ends with it, and
        // nothing below is done any more.
        self.remember(&name, Some(&Refusal::Ended));
        let connected = match target {
            Some(target) => self.open(target).await,
            None => Err(Refusal::Unusual),
        };
        self.remember(&name, connected.as_ref().err());
        connected.map_err(|reason| {
            if self.logs_refusals && reason.is_a_rule() && self.may_log() {
                let shown = shown(Some(&name));
                eprintln!("a sandbox was refused a connection to {shown}: {reason}");
            }
            Refused {
                target: name,
                reason,
            }
        })
    }

    /// Why a host is refused, as a sentence, if that is known before a connection to it.
    /// For an address on the network and for this computer it is. Other names are not
    /// looked up here, so they can still lead to a place that is refused.
    ///
    /// The host is that of an [`Address`](crate::pages::Address), so the only thing that can
    /// be unusual in it are its characters. This does not count as a visit.
    pub async fn refusal(&self, host: &str, port: u16) -> Option<String> {
        let Some(target) = Target::parse(&format!("{host}:{port}"), None) else {
            return Some(unusual_name(host));
        };
        let mut allowed = self.judge_name(&target);
        // Nobody else is asked for these.
        if allowed.is_ok() && (target.is_address() || target.host == "localhost") {
            let found = self.look_up(&target.host, port).await;
            if found.iter().any(|(_, allowed)| !allowed) {
                allowed = Err(Refusal::NotPublic);
            }
        }
        let reason = allowed.err()?;
        let target = target.to_string();
        Some(Refused { target, reason }.to_string())
    }

    /// The addresses of a host, without brackets, if a connection to all of them is allowed.
    /// For a connection that another program makes: it has to go to one of these, and not to
    /// the name. An error is a sentence. This does not count as a visit.
    pub async fn addresses(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
        let Some(target) = Target::parse(&with_port(host, port), None) else {
            return Err(unusual_name(host));
        };
        self.checked(&target).await.map_err(|reason| {
            let target = target.to_string();
            Refused { target, reason }.to_string()
        })
    }

    /// The rules that need no lookup. That already tells the name to servers elsewhere.
    fn judge_name(&self, target: &Target) -> Result<(), Refusal> {
        let Target { host, port } = target;
        if self.closed_hosts.contains(host) {
            return Err(Refusal::ThisApp);
        }
        let is_address = target.is_address();
        match &self.reach {
            Reach::Sites(sites) if !is_address && sites.iter().any(|s| s.covers(host, *port)) => {}
            Reach::Public if *port == MAIL_PORT => return Err(Refusal::MailPort),
            Reach::Public => {}
            _ => return Err(Refusal::NotASite),
        }
        if !is_address && is_number(host) {
            return Err(Refusal::NotPublic);
        }
        Ok(())
    }

    async fn open(&self, target: &Target) -> Result<TcpStream, Refusal> {
        for address in self.checked(target).await? {
            let connecting = timeout(CONNECT_TIME_LIMIT, TcpStream::connect(address));
            if let Ok(Ok(server)) = connecting.await {
                return Ok(server);
            }
        }
        Err(Refusal::NoAnswer)
    }

    /// The rules for a target, up to the connection. Gives the addresses to connect to.
    async fn checked(&self, target: &Target) -> Result<Vec<SocketAddr>, Refusal> {
        self.judge_name(target)?;
        let Target { host, port } = target;
        let (found, ()) = tokio::join!(self.look_up(host, *port), self.look_up_app(*port));
        if found.is_empty() {
            return Err(Refusal::NotFound);
        }
        let is_app = |address: IpAddr| self.app_addresses.has(&self.closed_hosts, address);
        if found.iter().any(|(address, _)| is_app(address.ip())) {
            return Err(Refusal::ThisApp);
        }
        // One is enough: such a name was made to get around this check, or is a
        // name of the local network.
        if found.iter().any(|(_, allowed)| !allowed) {
            return Err(Refusal::NotPublic);
        }
        Ok(found.into_iter().map(|(address, _)| address).collect())
    }

    /// The addresses of a host, each with whether it may be reached. None if it is
    /// not found.
    async fn look_up(&self, host: &str, port: u16) -> Vec<(SocketAddr, bool)> {
        if let Some(lookup) = &self.lookup {
            return lookup(host, port).await;
        }
        let found = resolve(host, port).await;
        // For each connection, because networks change.
        let networks = match own_networks() {
            Ok(networks) => Some(networks),
            Err(error) => {
                if self.may_log() {
                    eprintln!("a sandbox cannot connect to any site: {error:#}");
                }
                None
            }
        };
        let allowed = |address| {
            let networks = networks.as_ref();
            networks.is_some_and(|networks| may_reach(address, networks))
        };
        let checked = found.into_iter().map(|found| (found, allowed(found.ip())));
        checked.collect()
    }

    /// Learns the addresses that the closed hosts have now.
    async fn look_up_app(&self, port: u16) {
        let look_up = async |host: &String| {
            let ask = || self.ask_for_app(host, port);
            self.app_addresses.look_up(host, ask).await;
        };
        join_all(self.closed_hosts.iter().map(look_up)).await;
    }

    fn ask_for_app(&self, host: &str, port: u16) -> Answer<IpAddr> {
        match &self.lookup {
            Some(lookup) => lookup(host, port)
                .map(|found| found.iter().map(|(address, _)| address.ip()).collect())
                .boxed(),
            // Without one of the `LOOKUPS`. Sandboxes could take them all, and there is
            // never more than one of these for each name.
            None => ask(host.to_owned(), port)
                .map(|found| found.iter().map(SocketAddr::ip).collect())
                .boxed(),
        }
    }

    fn remember(&self, target: &str, refusal: Option<&Refusal>) {
        let mut visits = self.lock_visits();
        if let Some(visit) = visits.iter_mut().find(|visit| visit.target == target) {
            // Once reached, it stays that way. Of the other answers, the first one stays.
            let has_no_answer = visit.refused == Some(Refusal::Ended.to_string());
            if refusal.is_none() || has_no_answer {
                visit.refused = refusal.map(Refusal::to_string);
            }
            return;
        }
        if visits.len() == MAX_VISITS {
            // Many refused ones must not hide one that was reached.
            let last_refused = visits.iter().rposition(|visit| visit.refused.is_some());
            match last_refused {
                Some(place) if refusal.is_none() => visits.remove(place),
                _ => return,
            };
        }
        visits.push(Visit {
            target: target.to_owned(),
            refused: refusal.map(Refusal::to_string),
        });
    }

    fn lock_visits(&self) -> MutexGuard<'_, Vec<Visit>> {
        self.visits.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether one more line may go to the log. A sandbox can ask as often as it
    /// likes, and must not fill the disk with that.
    pub(super) fn may_log(&self) -> bool {
        self.log_lines.fetch_add(1, Ordering::Relaxed) < MAX_LOG_LINES
    }
}

/// A host and a port, in the one form that the rules know.
pub(super) struct Target {
    /// An address without brackets, or a name in lower case and without a dot at
    /// its end.
    host: String,
    pub(super) port: u16,
}

impl Target {
    /// Reads `host:port`. Without a port, it is `default_port`. `None` if there is
    /// none, or if anything is unusual.
    pub(super) fn parse(text: &str, default_port: Option<u16>) -> Option<Target> {
        let (host, port) = split_port(text);
        Some(Target {
            host: usual_host(host)?,
            port: match port {
                Some(port) => number(port)?,
                None => default_port?,
            },
        })
    }

    fn is_address(&self) -> bool {
        self.host.parse::<IpAddr>().is_ok()
    }

    /// The host as in the address of a page.
    pub(super) fn url_host(&self) -> String {
        match self.host.contains(':') {
            true => format!("[{}]", self.host),
            false => self.host.clone(),
        }
    }
}

/// As the operator sees it.
impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.url_host())?;
        match self.port {
            80 | 443 => Ok(()),
            port => write!(f, ":{port}"),
        }
    }
}

/// Why a target was not reached. Shown as it is stored in a [`Visit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    NotASite,
    NotPublic,
    ThisApp,
    MailPort,
    Unusual,
    NotFound,
    NoAnswer,
    /// The sandbox ended before anything else was known.
    Ended,
}

impl Refusal {
    /// Whether the target is not allowed. Otherwise it does not work.
    fn is_a_rule(self) -> bool {
        !matches!(self, Refusal::NotFound | Refusal::NoAnswer | Refusal::Ended)
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refusal::NotASite => "not one of the sites of this agent",
            Refusal::NotPublic => "in the local network or not public",
            Refusal::ThisApp => "this app",
            Refusal::MailPort => "port 25 is closed",
            Refusal::Unusual => "not allowed",
            Refusal::NotFound => "not found",
            Refusal::NoAnswer => "no answer",
            Refusal::Ended => "no answer before the end",
        })
    }
}

/// The answer to a sandbox that could not be connected. Shown as a sentence.
pub(super) struct Refused {
    target: String,
    reason: Refusal,
}

impl Refused {
    pub(super) fn status(&self) -> &'static str {
        match self.reason.is_a_rule() {
            true => "403 Forbidden",
            false => "502 Bad Gateway",
        }
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Refused { target, reason } = self;
        match reason {
            Refusal::MailPort => write!(f, "{target} cannot be reached, because {reason}."),
            Refusal::NotFound => write!(f, "{target} could not be found."),
            Refusal::NoAnswer | Refusal::Ended => write!(f, "{target} gave {reason}."),
            _ => write!(f, "{target} is {reason}."),
        }
    }
}

fn unusual_name(host: &str) -> String {
    format!(
        "{host} cannot be reached, because between the dots of a name, only letters, \
         digits and hyphens are allowed."
    )
}

/// The target for the log. The text comes from the sandbox, so it is only shown
/// if it looks like an address.
pub(super) fn shown(target: Option<&str>) -> &str {
    let is_address = |target: &&str| {
        (1..=MAX_SHOWN_BYTES).contains(&target.len())
            && target
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-:[]".contains(&byte))
    };
    target.filter(is_address).unwrap_or(UNUSUAL)
}

/// The host and the port, if there is one. The colons of an IPv6 address are in
/// brackets.
fn split_port(text: &str) -> (&str, Option<&str>) {
    match text.rsplit_once(':') {
        Some((host, port)) if !port.ends_with(']') => (host, Some(port)),
        _ => (text, None),
    }
}

/// See [`Target`]. `None` if it is neither an address nor a usual name.
fn usual_host(text: &str) -> Option<String> {
    let in_brackets = text
        .strip_prefix('[')
        .and_then(|text| text.strip_suffix(']'));
    if let Some(address) = in_brackets {
        return Some(address.parse::<Ipv6Addr>().ok()?.to_string());
    }
    let name = text.strip_suffix('.').unwrap_or(text);
    let is_usual = |part: &str| {
        let mut bytes = part.bytes();
        (1..=MAX_PART_BYTES).contains(&part.len())
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    let usual = name.len() <= MAX_NAME_BYTES && name.split('.').all(is_usual);
    usual.then(|| name.to_ascii_lowercase())
}

/// Reads digits only. `parse` would also take a sign.
pub(super) fn number<T: FromStr>(text: &str) -> Option<T> {
    let digits = text.bytes().all(|byte| byte.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

/// Whether some resolvers would read a name as an IPv4 address, such as `127.1`,
/// `2130706433` or `0x7f.1`. No name of the internet ends like that.
fn is_number(name: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or(name);
    last.starts_with("0x") || last.bytes().all(|byte| byte.is_ascii_digit())
}

/// `ask` for a sandbox, with one of the `LOOKUPS`.
async fn resolve(host: &str, port: u16) -> Vec<SocketAddr> {
    let Ok(permit) = LOOKUPS.acquire().await else {
        return Vec::new();
    };
    let host = host.to_owned();
    // A task of its own, because the thread goes on even if the sandbox ends
    // meanwhile. The place is only free after that.
    let lookup = tokio::spawn(async move {
        let _permit = permit;
        ask(host, port).await
    });
    lookup.await.unwrap_or_default()
}

/// Asks the name service of this computer. Empty if the name is not found.
async fn ask(host: String, port: u16) -> Vec<SocketAddr> {
    let found = lookup_host((host, port)).await;
    found.map(Iterator::collect).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::sync::Arc;

    use futures_util::poll;
    use tokio::net::{TcpListener, TcpSocket};

    use super::*;
    use crate::sandbox::addresses::{is_public, networks_of_interfaces};

    fn site(text: &str) -> Site {
        let (host, port) = split_port(text);
        Site {
            host: host.to_owned(),
            port: port.map(|port| port.parse().unwrap()),
        }
    }

    fn sites(names: &[&str]) -> Reach {
        Reach::Sites(names.iter().map(|name| site(name)).collect())
    }

    fn owned(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    /// A lookup that knows these names, and allows all of their addresses.
    fn names(
        known: &'static [(&str, &[&str])],
    ) -> impl Fn(&str, u16) -> Vec<(SocketAddr, bool)> + Send + Sync + 'static {
        move |host, port| {
            let found = known.iter().find(|(name, _)| *name == host);
            let addresses = found.map_or(&[][..], |(_, addresses)| addresses);
            let address = |text: &&str| (SocketAddr::new(text.parse().unwrap(), port), true);
            addresses.iter().map(address).collect()
        }
    }

    /// Why the gate does not open for `target`, or `None` if it does.
    async fn refusal(gate: &Gate, target: &str) -> Option<Refusal> {
        let target = Target::parse(target, None);
        let connected = gate.connect(target.as_ref()).await;
        connected.err().map(|refused| refused.reason)
    }

    async fn local_server() -> (TcpListener, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        (listener, address)
    }

    /// Without a stand-in for the lookup, and without the internet: these names
    /// and addresses are known here.
    #[tokio::test]
    async fn this_computer_is_refused() {
        let (_listener, address) = local_server().await;
        let port = address.port();
        let gate = Gate::new(Reach::Public, Vec::new());
        let mut hosts = owned(&["localhost", "LOCALHOST.", "0.0.0.0", "[::ffff:127.0.0.1]"]);
        for network in networks_of_interfaces().unwrap() {
            hosts.push(match network.address {
                IpAddr::V4(address) => address.to_string(),
                IpAddr::V6(address) => format!("[{address}]"),
            });
        }
        for host in hosts {
            let reason = refusal(&gate, &format!("{host}:{port}")).await;
            assert_eq!(reason, Some(Refusal::NotPublic), "{host}");
        }
    }

    /// What can be known before anything connects. The names are not looked up.
    #[tokio::test]
    async fn a_refusal_can_be_asked_for() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let gate = |reach| {
            let asked = asked.clone();
            let lookup = move |host: &str, port| {
                asked.lock().unwrap().push(host.to_owned());
                let address = host.parse().unwrap_or(IpAddr::from([127, 0, 0, 1]));
                vec![(SocketAddr::new(address, port), is_public(address))]
            };
            Gate::with_lookup(reach, owned(&["manager.example:8000"]), lookup)
        };
        let of_sites = "is not one of the sites of this agent.";
        let local = "is in the local network or not public.";

        let gates = [gate(sites(&["example.com"])), gate(Reach::Public)];
        for (host, port, with_sites, public) in [
            ("www.example.com", 443, None, None),
            ("example.net", 443, Some(of_sites), None),
            (
                "manager.example",
                80,
                Some("is this app."),
                Some("is this app."),
            ),
            ("127.1", 80, Some(of_sites), Some(local)),
            ("10.0.0.1", 80, Some(of_sites), Some(local)),
            ("[::1]", 80, Some(of_sites), Some(local)),
            ("localhost", 80, Some(of_sites), Some(local)),
            ("1.1.1.1", 80, Some(of_sites), None),
        ] {
            for (gate, expected) in gates.iter().zip([with_sites, public]) {
                let refusal = gate.refusal(host, port).await;
                assert_eq!(refusal, expected.map(|reason| format!("{host} {reason}")));
            }
        }
        let [_, public] = &gates;
        let mail = "example.net:25 cannot be reached, because port 25 is closed.";
        assert_eq!(public.refusal("example.net", 25).await.unwrap(), mail);
        // It says what is wrong, for the agent that has written it.
        let unusual = "a_b.example cannot be reached, because between the dots of a name, only \
                       letters, digits and hyphens are allowed.";
        assert_eq!(public.refusal("a_b.example", 80).await.unwrap(), unusual);

        assert_eq!(
            *asked.lock().unwrap(),
            ["10.0.0.1", "::1", "localhost", "1.1.1.1"]
        );
        assert!(gates.iter().all(|gate| gate.visits().is_empty()));
    }

    #[tokio::test]
    async fn addresses_are_only_given_if_all_may_be_reached() {
        let lookup = |host: &str, port| {
            let found: &[&str] = match host {
                "public.example" => &["1.1.1.1", "2606:4700::1111"],
                "nas.example" => &["1.1.1.1", "192.168.1.5"],
                "manager.example" => &["9.9.9.9"],
                "mail.example" => &["1.1.1.1"],
                "fd00::1" => &["fd00::1"],
                _ => &[],
            };
            let address = |text: &&str| {
                let address: IpAddr = text.parse().unwrap();
                (SocketAddr::new(address, port), is_public(address))
            };
            found.iter().map(address).collect()
        };
        let gate = Gate::with_lookup(Reach::Public, owned(&["manager.example:8000"]), lookup);

        let found = gate.addresses("public.example", 22).await;
        let public = ["1.1.1.1:22", "[2606:4700::1111]:22"].map(|text| text.parse().unwrap());
        assert_eq!(found, Ok(public.to_vec()));

        let local = "is in the local network or not public.";
        for (host, port, expected) in [
            ("nas.example", 22, format!("nas.example:22 {local}")),
            (
                "manager.example",
                22,
                "manager.example:22 is this app.".to_owned(),
            ),
            (
                "no.example",
                22,
                "no.example:22 could not be found.".to_owned(),
            ),
            (
                "mail.example",
                25,
                "mail.example:25 cannot be reached, because port 25 is closed.".to_owned(),
            ),
            // Without brackets, as in a login.
            ("fd00::1", 22, format!("[fd00::1]:22 {local}")),
        ] {
            assert_eq!(gate.addresses(host, port).await, Err(expected), "{host}");
        }
        assert!(gate.visits().is_empty());
    }

    #[tokio::test]
    async fn a_name_with_one_local_address_is_refused() {
        let (listener, address) = local_server().await;
        // The first one would work.
        let lookup = move |_: &str, port| {
            let local = SocketAddr::from(([127, 0, 0, 1], port));
            vec![(address, true), (local, false)]
        };
        for reach in [Reach::Public, sites(&["example.com"])] {
            let gate = Gate::with_lookup(reach, Vec::new(), lookup);

            let reason = refusal(&gate, "example.com:443").await;

            assert_eq!(reason, Some(Refusal::NotPublic));
        }
        let mut connection = pin!(listener.accept());
        assert!(poll!(&mut connection).is_pending());
    }

    #[tokio::test]
    async fn the_checked_address_is_the_one_that_is_used() {
        let (listener, address) = local_server().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let lookup = move |_: &str, port| match counter.fetch_add(1, Ordering::Relaxed) {
            0 => vec![(address, true)],
            _ => vec![(SocketAddr::from(([127, 0, 0, 2], port)), true)],
        };
        let gate = Gate::with_lookup(Reach::Public, Vec::new(), lookup);

        assert_eq!(refusal(&gate, "example.com:443").await, None);

        listener.accept().await.unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    /// The clock jumps to the next timer whenever everything is waiting.
    #[tokio::test(start_paused = true)]
    async fn the_addresses_are_tried_in_turn() {
        let (_listener, good) = local_server().await;
        // Bound until the end, so that nobody else gets the port, and nothing listens there.
        let bound = TcpSocket::new_v4().unwrap();
        bound.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let closed = bound.local_addr().unwrap();
        // Has room for one connection that nobody accepts. Another one waits.
        let silent = TcpSocket::new_v4().unwrap();
        silent.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let silent = silent.listen(0).unwrap();
        let silent = silent.local_addr().unwrap();
        let _first = TcpStream::connect(silent).await.unwrap();
        let lookup = move |host: &str, _| match host {
            "good.example" => vec![(closed, true), (silent, true), (good, true)],
            "bad.example" => vec![(closed, true), (silent, true)],
            _ => Vec::new(),
        };
        let gate = Gate::with_lookup(Reach::Public, Vec::new(), lookup);

        for (target, reason) in [
            ("good.example:443", None),
            ("bad.example:443", Some(Refusal::NoAnswer)),
        ] {
            let start = Instant::now();
            assert_eq!(refusal(&gate, target).await, reason);
            assert_eq!(start.elapsed().as_secs(), 10, "{target}");
        }
        let missing = refusal(&gate, "missing.example:443").await;
        assert_eq!(missing, Some(Refusal::NotFound));
    }

    #[tokio::test]
    async fn the_name_of_the_app_is_refused() {
        // Of this computer, so that nothing goes out even if this fails.
        const KNOWN: &[(&str, &[&str])] = &[
            ("one.example", &["127.0.0.2"]),
            ("two.example", &["127.0.0.3", "::1"]),
            ("other.example", &["127.0.0.4", "127.0.0.2"]),
            ("another.example", &["::1"]),
            ("127.0.0.2", &["127.0.0.2"]),
            ("127.0.0.5", &["127.0.0.5"]),
            ("::1", &["::1"]),
        ];
        let closed = [
            "One.Example",
            "two.example.:8000",
            "gone.example",
            "127.0.0.5:8000",
        ];
        let gate = |reach| Gate::with_lookup(reach, owned(&closed), names(KNOWN));
        let public = gate(Reach::Public);
        let listed = gate(sites(&["example"]));

        for target in [
            "one.example:443",
            "one.example:7420",
            "ONE.example.:80",
            "two.example:80",
            "two.example:8000",
            "gone.example:443",
            // Other names with the same addresses.
            "other.example:443",
            "another.example:443",
        ] {
            for gate in [&public, &listed] {
                let reason = refusal(gate, target).await;
                assert_eq!(reason, Some(Refusal::ThisApp), "{target}");
            }
        }
        for target in ["127.0.0.2:443", "127.0.0.5:443", "[::1]:443"] {
            let reason = refusal(&public, target).await;
            assert_eq!(reason, Some(Refusal::ThisApp), "{target}");
        }
    }

    #[tokio::test]
    async fn the_app_stays_closed_when_its_name_is_not_found_any_more() {
        let (_listener, server) = local_server().await;
        let calls = AtomicUsize::new(0);
        // Of this computer, so that nothing goes out even if this fails.
        let lookup = move |host: &str, port| {
            let found: &[&str] = match host {
                "app.example" => match calls.fetch_add(1, Ordering::Relaxed) {
                    0 => &["127.0.0.2", "::1"],
                    // The name service has answered only for one of the two kinds.
                    1..4 => &["127.0.0.3"],
                    _ => &[],
                },
                // Known on other computers only.
                "gone.example" => &[],
                "example.com" => return vec![(server, true)],
                address => &[address],
            };
            let address = |text: &&str| (SocketAddr::new(text.parse().unwrap(), port), true);
            found.iter().map(address).collect()
        };
        let closed = owned(&["gone.example", "app.example:8000"]);
        let gate = Gate::with_lookup(Reach::Public, closed, lookup);

        for _ in 0..4 {
            for target in ["127.0.0.2:443", "[::1]:443"] {
                let reason = refusal(&gate, target).await;
                assert_eq!(reason, Some(Refusal::ThisApp), "{target}");
            }
        }
        let reason = refusal(&gate, "127.0.0.3:443").await;
        assert_eq!(reason, Some(Refusal::ThisApp));
        assert_eq!(refusal(&gate, "example.com:443").await, None);
    }

    /// A gate for all public sites whose lookup of `app.example` takes this long each time,
    /// and finds this. `example.com` leads to a server here. Counts the lookups.
    fn slow_gate(
        answers: impl Fn(usize) -> (Duration, &'static [&'static str]) + Send + Sync + 'static,
        server: SocketAddr,
    ) -> (Gate, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let lookup = move |host: &str, port| {
            let address = |text: &str| (SocketAddr::new(text.parse().unwrap(), port), true);
            let (time, found) = match host {
                "app.example" => {
                    let (time, found) = answers(counter.fetch_add(1, Ordering::Relaxed));
                    (time, found.iter().map(|text| address(text)).collect())
                }
                "example.com" => (Duration::ZERO, vec![(server, true)]),
                text => (Duration::ZERO, vec![address(text)]),
            };
            sleep(time).map(|()| found).boxed()
        };
        let gate = Gate {
            lookup: Some(Box::new(lookup)),
            ..Gate::with_lookup(Reach::Public, owned(&["app.example"]), |_, _| Vec::new())
        };
        (gate, calls)
    }

    const AGES: Duration = Duration::from_secs(1000);

    /// The clock jumps to the next timer whenever everything is waiting.
    #[tokio::test(start_paused = true)]
    async fn a_name_of_the_app_without_an_answer_does_not_hold_up_a_connection() {
        let (_listener, server) = local_server().await;
        // Known since the first lookup. Then the name service gives no answer any more.
        let answers = |call| match call {
            0 => (Duration::ZERO, &["127.0.0.2"][..]),
            _ => (AGES, &["127.0.0.3"][..]),
        };
        let (gate, calls) = slow_gate(answers, server);
        assert_eq!(refusal(&gate, "example.com:443").await, None);

        let start = Instant::now();
        assert_eq!(refusal(&gate, "example.com:443").await, None);
        assert_eq!(start.elapsed().as_secs(), 2);
        let reason = refusal(&gate, "127.0.0.2:443").await;
        assert_eq!(reason, Some(Refusal::ThisApp));
        // They all share one lookup, and it has had its time.
        for _ in 0..20 {
            assert_eq!(refusal(&gate, "example.com:443").await, None);
        }
        assert_eq!(start.elapsed().as_secs(), 2);
        assert_eq!(calls.load(Ordering::Relaxed), 2);

        // What it finds in the end counts, although nobody has waited for it.
        sleep(AGES).await;
        for address in ["127.0.0.2:443", "127.0.0.3:443"] {
            let reason = refusal(&gate, address).await;
            assert_eq!(reason, Some(Refusal::ThisApp), "{address}");
        }
        assert_eq!(calls.load(Ordering::Relaxed), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_open_before_the_first_lookup_of_the_app_has_ended() {
        let (_listener, server) = local_server().await;
        let minute = Duration::from_secs(60);
        let (gate, _) = slow_gate(move |_| (minute, &["127.0.0.2"]), server);

        // The app cannot know yet whether this is its own address.
        let start = Instant::now();
        let reason = refusal(&gate, "127.0.0.2:443").await;

        assert_eq!(reason, Some(Refusal::ThisApp));
        assert_eq!(start.elapsed().as_secs(), 60);
        // If the name is not found, it does not refuse everything, as before.
        let (gate, _) = slow_gate(move |_| (minute, &[]), server);
        let start = Instant::now();
        assert_eq!(refusal(&gate, "example.com:443").await, None);
        assert_eq!(start.elapsed().as_secs(), 60);
        assert_eq!(refusal(&gate, "example.com:443").await, None);
        assert_eq!(start.elapsed().as_secs(), 62);
        let reason = refusal(&gate, "app.example:443").await;
        assert_eq!(reason, Some(Refusal::ThisApp));
    }

    /// A program that gives up at once must not keep the app from learning the address.
    #[tokio::test(start_paused = true)]
    async fn a_lookup_of_the_app_goes_on_without_the_connection() {
        let (_listener, server) = local_server().await;
        let (gate, calls) = slow_gate(|_| (Duration::from_secs(1), &["127.0.0.2"]), server);
        for _ in 0..5 {
            let connecting = refusal(&gate, "example.com:443");
            assert!(
                timeout(Duration::from_millis(100), connecting)
                    .await
                    .is_err()
            );
        }

        sleep(Duration::from_secs(1)).await;

        assert_eq!(calls.load(Ordering::Relaxed), 1);
        let known = gate.app_addresses.learn("app.example", &[]);
        assert_eq!(known, Some(vec![IpAddr::from([127, 0, 0, 2])]));
    }

    /// The first lookup of a name is waited for in any case, so no other test may use this
    /// one. Nobody is asked for an address.
    #[tokio::test]
    async fn sandboxes_cannot_hold_up_a_lookup_of_the_app() {
        let _all = LOOKUPS.acquire_many(MAX_LOOKUPS).await.unwrap();

        let learning = Gate::learn_closed(owned(&["127.0.0.99"]));

        let in_time = timeout(Duration::from_secs(10), learning).await;
        assert!(in_time.is_ok());
    }

    #[test]
    fn a_name_of_the_app_that_was_never_found_is_reported_once() {
        let [one, two] = ["127.0.0.2", "::1"].map(|text| text.parse::<IpAddr>().unwrap());
        let known = AppAddresses::default();

        assert_eq!(known.learn("a.example", &[]), None);
        assert_eq!(known.learn("a.example", &[]), Some(vec![]));
        assert_eq!(known.learn("a.example", &[one]), Some(vec![one]));
        // Each name by itself.
        assert_eq!(known.learn("b.example", &[two]), Some(vec![two]));
        assert_eq!(known.learn("b.example", &[]), Some(vec![two]));
        assert_eq!(known.learn("a.example", &[two, one]), Some(vec![one, two]));
    }

    #[test]
    fn all_gates_of_the_program_know_the_same_addresses_of_the_app() {
        let real = || Gate::new(Reach::Public, Vec::new()).app_addresses;
        let test = || Gate::with_lookup(Reach::Public, Vec::new(), |_, _| Vec::new()).app_addresses;

        assert!(Arc::ptr_eq(&real(), &real()));
        assert!(!Arc::ptr_eq(&real(), &test()));
        assert!(!Arc::ptr_eq(&test(), &test()));
    }

    /// The name of this computer is known here, so nobody else is asked.
    #[tokio::test]
    async fn a_gate_knows_what_was_learned_before_it() {
        Gate::learn_closed(owned(&["localhost:8000"])).await;

        let gate = Gate::new(Reach::Public, Vec::new());

        let known = gate.app_addresses.learn("localhost", &[]);
        assert!(known.is_some_and(|known| known.iter().any(IpAddr::is_loopback)));
    }

    #[tokio::test]
    async fn only_names_that_are_allowed_are_looked_up() {
        // A lookup already tells the name to servers elsewhere.
        let lookup = |host: &str, _: u16| panic!("{host} was looked up");
        let gate = Gate::with_lookup(sites(&["example.com"]), Vec::new(), lookup);

        for target in ["secret.example.net:443", "example.com:22"] {
            assert_eq!(refusal(&gate, target).await, Some(Refusal::NotASite));
        }
    }

    #[tokio::test]
    async fn mail_delivery_is_closed() {
        let (_listener, address) = local_server().await;
        let gate = |reach| Gate::with_lookup(reach, Vec::new(), move |_, _| vec![(address, true)]);

        let public = gate(Reach::Public);
        for (target, reason) in [
            ("example.com:25", Some(Refusal::MailPort)),
            ("1.1.1.1:25", Some(Refusal::MailPort)),
            ("example.com:22", None),
            ("example.com:587", None),
        ] {
            assert_eq!(refusal(&public, target).await, reason, "{target}");
        }
        // Written down by the operator.
        let listed = gate(sites(&["example.com:25"]));
        assert_eq!(refusal(&listed, "example.com:25").await, None);
    }

    #[tokio::test]
    async fn an_address_as_the_host_needs_all_public_sites() {
        let (_listener, address) = local_server().await;
        let gate = |reach| Gate::with_lookup(reach, Vec::new(), move |_, _| vec![(address, true)]);
        let public = gate(Reach::Public);
        let listed = gate(sites(&["1.1.1.1", "1.1", "2606:4700::1111"]));

        for target in ["1.1.1.1:443", "[2606:4700::1111]:443"] {
            assert_eq!(refusal(&public, target).await, None, "{target}");
            let reason = refusal(&listed, target).await;
            assert_eq!(reason, Some(Refusal::NotASite), "{target}");
        }
        // Some resolvers read these as an address.
        for host in [
            "127.1",
            "2130706433",
            "0x7f.1",
            "1.0x7F",
            "0177.0.0.1",
            "1.2.3.4.5",
        ] {
            let reason = refusal(&public, &format!("{host}:443")).await;
            assert_eq!(reason, Some(Refusal::NotPublic), "{host}");
        }
    }

    #[test]
    fn a_target_has_one_form() {
        for (text, shown) in [
            ("example.com:443", "example.com"),
            ("example.com:80", "example.com"),
            ("WWW.Example.COM.:8080", "www.example.com:8080"),
            ("xn--espaa-rta.es:22", "xn--espaa-rta.es:22"),
            ("1.1.1.1:443", "1.1.1.1"),
            ("1.1.1.1.:53", "1.1.1.1:53"),
            ("[2606:4700:0:0::1111]:443", "[2606:4700::1111]"),
            ("[2606:4700::1111]:22", "[2606:4700::1111]:22"),
        ] {
            let target = Target::parse(text, None).unwrap();
            assert_eq!(target.to_string(), shown, "{text}");
        }
        let without_port = Target::parse("example.com", Some(8080)).unwrap();
        assert_eq!(without_port.to_string(), "example.com:8080");

        let long = format!("{}com:443", "a.".repeat(126));
        assert!(Target::parse(&long, None).is_none());
        assert!(Target::parse(&long[2..], None).is_some());

        let part = |length| Target::parse(&format!("{}.com:443", "a".repeat(length)), None);
        assert!(part(63).is_some());
        assert!(part(64).is_none());
    }

    #[test]
    fn an_unusual_target_is_not_understood() {
        for text in [
            "",
            ":443",
            "example.com",
            "example.com:",
            "example.com:+443",
            "example.com: 443",
            "example.com:65536",
            "example.com:https",
            "example.com..:443",
            ".example.com:443",
            "a..example.com:443",
            "example.com:443:443",
            "user@example.com:443",
            "example.net#example.com:443",
            "example.net\\.example.com:443",
            "example.net/example.com:443",
            "example.net%2eexample.com:443",
            "example.net\0.example.com:443",
            "under_score.example.com:443",
            "españa.es:443",
            "::1:443",
            "[::1:443",
            "[::1]443",
            "[127.0.0.1]:443",
            "[example.com]:443",
            "[fe80::1%lo]:443",
            "[[::1]]:443",
        ] {
            assert!(Target::parse(text, None).is_none(), "{text:?}");
        }
    }

    #[tokio::test]
    async fn an_unusual_target_is_refused() {
        let gate = Gate::with_lookup(Reach::Public, Vec::new(), |_, _| panic!("looked up"));

        assert_eq!(
            refusal(&gate, "a_b.example:443").await,
            Some(Refusal::Unusual)
        );

        let visit = Visit {
            target: "an unusual address".to_owned(),
            refused: Some("not allowed".to_owned()),
        };
        assert_eq!(gate.visits(), [visit]);
    }

    #[tokio::test]
    async fn visits_name_each_target_once_and_at_most_50() {
        let (_listener, address) = local_server().await;
        let answers = Arc::new(AtomicUsize::new(0));
        let counter = answers.clone();
        // Only the first lookup finds nothing.
        let lookup = move |_: &str, _| match counter.fetch_add(1, Ordering::Relaxed) {
            0 => Vec::new(),
            _ => vec![(address, true)],
        };
        let gate = Gate::with_lookup(
            sites(&["example.com", "example.org:22"]),
            Vec::new(),
            lookup,
        );
        let visit = |target: &str, refused: Option<&str>| Visit {
            target: target.to_owned(),
            refused: refused.map(str::to_owned),
        };

        refusal(&gate, "example.com:443").await;
        assert_eq!(gate.visits(), [visit("example.com", Some("not found"))]);

        for target in ["Example.com.:443", "example.com:80", "example.org:22"] {
            assert_eq!(refusal(&gate, target).await, None);
        }
        refusal(&gate, "example.org:443").await;
        refusal(&gate, "example.org:443").await;
        let refused = Some("not one of the sites of this agent");
        let expected = [
            visit("example.com", None),
            visit("example.org:22", None),
            visit("example.org", refused),
        ];
        assert_eq!(gate.visits(), expected);

        for number in 0..60 {
            refusal(&gate, &format!("{number}.example.net:443")).await;
        }
        let visits = gate.visits();
        assert_eq!(visits.len(), 50);
        assert_eq!(visits[..3], expected);
        assert_eq!(visits[49], visit("46.example.net", refused));
    }

    /// As when the command ends. Then nobody waits for a connection any more.
    #[tokio::test(start_paused = true)]
    async fn a_target_is_a_visit_before_there_is_an_answer() {
        let (_listener, address) = local_server().await;
        let lookup = move |host: &str, _| match host {
            "gone.example" => Vec::new(),
            _ => vec![(address, true)],
        };
        let second = Duration::from_secs(1);
        let gate = Gate::with_lookup(Reach::Public, Vec::new(), lookup).answering_after(second);
        let leaves = async |target| {
            let connecting = timeout(second / 2, refusal(&gate, target)).await;
            assert!(connecting.is_err(), "{target}");
        };
        let visit = |target: &str, refused: Option<&str>| Visit {
            target: target.to_owned(),
            refused: refused.map(str::to_owned),
        };
        let ended = Some("no answer before the end");

        for _ in 0..2 {
            leaves("example.com:443").await;
            assert_eq!(gate.visits(), [visit("example.com", ended)]);
        }
        // Another connection to it got an answer.
        leaves("gone.example:443").await;
        refusal(&gate, "gone.example:443").await;
        refusal(&gate, "example.com:443").await;
        let answered = [
            visit("example.com", None),
            visit("gone.example", Some("not found")),
        ];
        assert_eq!(gate.visits(), answered);
        for target in ["example.com:443", "gone.example:443"] {
            leaves(target).await;
        }
        assert_eq!(gate.visits(), answered);
    }

    #[tokio::test]
    async fn refused_targets_do_not_hide_one_that_was_reached() {
        let (_listener, address) = local_server().await;
        let reach = sites(&["example.com", "example.org"]);
        let gate = Gate::with_lookup(reach, Vec::new(), move |_, _| vec![(address, true)]);
        refusal(&gate, "example.com:443").await;
        for number in 0..60 {
            refusal(&gate, &format!("{number}.example.net:443")).await;
        }

        refusal(&gate, "example.org:443").await;

        let visits = gate.visits();
        assert_eq!(visits.len(), MAX_VISITS);
        let reached = visits.iter().filter(|visit| visit.refused.is_none());
        let reached: Vec<_> = reached.map(|visit| &*visit.target).collect();
        assert_eq!(reached, ["example.com", "example.org"]);
        // The other ones are still in their order.
        assert_eq!(visits[1].target, "0.example.net");
        assert_eq!(visits[48].target, "47.example.net");

        for number in 0..60 {
            refusal(&gate, &format!("{number}.example.com:443")).await;
        }
        let visits = gate.visits();
        assert_eq!(visits.len(), MAX_VISITS);
        assert!(visits.iter().all(|visit| visit.refused.is_none()));
        assert_eq!(visits[0].target, "example.com");
    }

    #[test]
    fn a_visit_is_stored_as_json() {
        let text = r#"[{"target":"a.example","refused":null},{"target":"b.example:22","refused":"no answer"}]"#;

        let visits: Vec<Visit> = serde_json::from_str(text).unwrap();

        assert_eq!(visits[1].refused.as_deref(), Some("no answer"));
        assert_eq!(serde_json::to_string(&visits).unwrap(), text);
    }

    #[test]
    fn the_log_gets_at_most_20_refusals() {
        let gate = Gate::new(Reach::Public, Vec::new());

        let logged = (0..100).filter(|_| gate.may_log()).count();

        assert_eq!(logged, 20);
    }
}
