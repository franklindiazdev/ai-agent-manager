//! What each agent may use: commands, sites of the internet, folders, and General.
//!
//! The operator decides it, and the app keeps it in the database and never in the
//! file of the agent. Folders are checked when they are chosen and again before
//! each use, because anything can happen to them in the meantime.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
use std::iter;
use std::net::{IpAddr, Ipv6Addr};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use idna::AsciiDenyList;
use idna::uts46::{DnsLength, Hyphens, Uts46};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;

use crate::agents::store::AgentError;
use crate::api::App;
use crate::config::Config;
use crate::events::Event;
use crate::run_folder::contents;
use crate::words::quoted;

const MAX_SITES: usize = 100;
/// Besides the working folder.
const MAX_FOLDERS: usize = 20;
/// How deep below a folder repositories are looked for, and how many entries are looked
/// at for that.
const REPO_LEVELS: usize = 3;
const MAX_ENTRIES: usize = 200_000;
/// How many repositories there may be in all folders of an agent together.
///
/// Bubblewrap takes at most 9000 arguments. A repository on the last level needs 12 of
/// them: three for its own mount, and three for each of the folders on the way to it. So
/// these are at most 6000. All else that a command needs is less than 300.
const MAX_REPOS: usize = 500;
/// How often a save begins again because another one was faster.
const MAX_TRIES: usize = 5;
/// How many links `way` follows. Linux does not follow more either.
const MAX_LINKS: usize = 40;
/// How long the page waits for the folders of an agent, all of them together.
const GLANCE_TIME: Duration = Duration::from_secs(2);
/// The ports of a site without one of its own.
const WEB_PORTS: [u16; 2] = [80, 443];
/// Folders at the top that belong to the system, besides those that begin with
/// `lib`.
const SYSTEM: &[&str] = &[
    "bin", "boot", "dev", "etc", "opt", "proc", "root", "run", "sbin", "snap", "sys", "tmp", "usr",
    "var",
];

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Internet {
    None,
    /// Only the sites of the list.
    Sites,
    /// Every address that is public.
    Public,
}

impl Internet {
    /// As it is stored.
    fn name(self) -> &'static str {
        match self {
            Internet::None => "none",
            Internet::Sites => "sites",
            Internet::Public => "public",
        }
    }
}

impl FromSql for Internet {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Internet> {
        let name = value.as_str()?;
        [Internet::None, Internet::Sites, Internet::Public]
            .into_iter()
            .find(|internet| internet.name() == name)
            .ok_or(FromSqlError::InvalidType)
    }
}

/// A site and everything below it, such as `www.example.com` for `example.com`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Site {
    /// In lower case, and in the form that has only ASCII characters.
    pub host: String,
    /// Without one, it is the two ports of the web.
    pub port: Option<u16>,
}

impl Site {
    /// Understands a site as people type or paste it.
    pub fn parse(text: &str) -> Result<Site, AccessError> {
        let refuse = |message: String| Err(AccessError::new("sites", message));
        let text = text.trim_matches(|c: char| c.is_whitespace() || c == ',');
        let ends_name = ['/', '?', '#'];
        let text = match text.split_once("://") {
            // Otherwise it is another address, in the path of this one.
            Some((scheme, rest)) if !scheme.contains(ends_name) => rest,
            _ => text,
        };
        let text = text.split(ends_name).next().unwrap_or_default();

        let address = |text: &str| {
            refuse(format!(
                "{text} is an address. Write the name of the site, such as example.com."
            ))
        };
        // With its colons, it would look like a name with a port.
        let bare = text.trim_start_matches('[').split([']', '%']).next();
        if let Some(bare) = bare.filter(|bare| bare.parse::<Ipv6Addr>().is_ok()) {
            return address(bare);
        }

        let (name, port) = match text.rsplit_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (text, None),
        };
        let bare = name.strip_prefix("*.").unwrap_or(name);
        let bare = bare.strip_suffix('.').unwrap_or(bare);
        if bare.is_empty() {
            return refuse("Write the name of a site, such as example.com.".to_owned());
        }
        let Some(host) = ascii_name(bare) else {
            // Such as `_`. Of the letters of other languages, not all can be in a name
            // either, but that is not for a sentence.
            let is_wrong =
                |c: char| c.is_ascii() && !c.is_ascii_alphanumeric() && !matches!(c, '-' | '.');
            let why = match bare.contains(is_wrong) {
                true => " Between the dots, a name has only letters, digits and hyphens.",
                false => "",
            };
            return refuse(format!(
                "{name} is not the name of a site.{why} Write it like example.com."
            ));
        };
        if host == "localhost" || host.ends_with(".localhost") {
            return refuse(format!(
                "{host} is this computer, which no agent can reach."
            ));
        }
        if is_address(&host) {
            return address(&host);
        }
        if !host.contains('.') {
            return refuse(format!(
                "{host} has no dot. Write the whole name of the site, such as example.com."
            ));
        }
        let port = port.map(|port| parse_port(&host, port));
        let port = port.transpose();
        Ok(Site {
            port: port.map_err(|message| AccessError::new("sites", message))?,
            host,
        })
    }

    /// Whether the site includes this port of this host.
    pub fn covers(&self, host: &str, port: u16) -> bool {
        let host = host.to_ascii_lowercase();
        let below = host.strip_suffix(&self.host);
        below.is_some_and(|below| below.is_empty() || below.ends_with('.'))
            && self
                .port
                .map_or(WEB_PORTS.contains(&port), |own| own == port)
    }
}

/// The name of a site in lower case and with only ASCII characters. `None` if it is
/// not one. It can still be a number, see [`is_address`].
pub(crate) fn ascii_name(name: &str) -> Option<String> {
    let name = Uts46::new().to_ascii(
        name.as_bytes(),
        AsciiDenyList::STD3,
        Hyphens::Allow,
        DnsLength::Verify,
    );
    Some(name.ok()?.into_owned())
}

/// Programs take a name whose last part is a number for an IPv4 address, also in
/// unusual spellings such as `127.1`. No real site has such a name.
pub(crate) fn is_address(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or_default();
    match last.strip_prefix("0x") {
        Some(number) => number.bytes().all(|b| b.is_ascii_hexdigit()),
        None => last.bytes().all(|b| b.is_ascii_digit()),
    }
}

/// The port after the name of a site. An error is a sentence.
pub(crate) fn parse_port(host: &str, text: &str) -> Result<u16, String> {
    // The standard library also takes a sign.
    let digits = text.bytes().all(|b| b.is_ascii_digit());
    let port = text.parse().ok().filter(|port| digits && *port > 0);
    port.ok_or_else(|| format!("The port of {host} must be a number from 1 to 65535."))
}

/// A host and a port in one text. The colons of an IPv6 address need brackets around them.
pub(crate) fn with_port(host: &str, port: impl fmt::Display) -> String {
    match host.contains(':') {
        true => format!("[{host}]:{port}"),
        false => format!("{host}:{port}"),
    }
}

impl TryFrom<String> for Site {
    type Error = AccessError;

    fn try_from(text: String) -> Result<Site, AccessError> {
        Site::parse(&text)
    }
}

impl From<Site> for String {
    fn from(site: Site) -> String {
        match site.port {
            Some(port) => format!("{}:{port}", site.host),
            None => site.host,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Folder {
    pub path: PathBuf,
    /// Otherwise, the agent can only read there.
    pub change: bool,
}

/// What makes a folder a Git repository, as it was found.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Repo {
    /// Its `.git`, which is a folder or a file, or a folder with another name in which
    /// Git keeps a repository, such as `shop.git`.
    pub path: PathBuf,
    pub inode: u64,
}

/// What an agent may use.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Access {
    pub commands: bool,
    pub internet: Internet,
    /// Only for `Internet::Sites`, but kept with the others.
    pub sites: Vec<Site>,
    /// Where commands start. The agent may change it.
    pub work_dir: PathBuf,
    pub folders: Vec<Folder>,
    /// Whether it may add notes and files to General. Every agent can read them.
    pub general: bool,
    /// The repositories that were in each folder that the agent may change, when it
    /// could change it for the first time or when the operator let it be looked
    /// through again. Nothing for a folder that has not been looked through, such as
    /// one that was given without commands. Only `set` decides this.
    #[serde(skip)]
    pub repos: BTreeMap<PathBuf, Vec<Repo>>,
}

/// One of the folders of an agent, and the field in which it was given.
#[derive(Clone, Copy)]
struct Given<'a> {
    field: &'static str,
    path: &'a Path,
    change: bool,
    /// Whether the agent has it already. Then "Check folders again" can help. If the
    /// operator has just typed it, that button does not have it yet.
    is_stored: bool,
}

impl Given<'_> {
    fn refuse(&self, message: impl Into<String>) -> AccessError {
        AccessError::new(self.field, message)
    }
}

impl Access {
    /// Whether its Internet setting includes this port of a host, which can be an address.
    /// Where the host leads is another question, see `Gate`.
    pub fn reaches(&self, host: &str, port: u16) -> bool {
        match self.internet {
            Internet::Public => true,
            // A site cannot be an address.
            Internet::Sites => {
                host.parse::<IpAddr>().is_err()
                    && self.sites.iter().any(|site| site.covers(host, port))
            }
            Internet::None => false,
        }
    }

    fn work_folder(&self) -> Given<'_> {
        Given {
            field: "work_dir",
            path: &self.work_dir,
            change: true,
            is_stored: false,
        }
    }

    /// `given` for what is stored.
    fn stored(&self) -> impl Iterator<Item = Given<'_>> {
        let is_stored = true;
        self.given().map(move |given| Given { is_stored, ..given })
    }

    /// All folders, as if they were new. The working folder is the first.
    fn given(&self) -> impl Iterator<Item = Given<'_>> {
        let more = self.folders.iter().map(|folder| Given {
            field: "folders",
            path: &folder.path,
            change: folder.change,
            is_stored: false,
        });
        iter::once(self.work_folder()).chain(more)
    }

    /// Whether `before` has allowed everything that this allows. Both have whole paths.
    /// `general` does not count, because it is not for commands.
    fn is_within(&self, before: &Access) -> bool {
        // Also a folder in one that the agent has.
        let has = |new: Given| {
            let mut old = before.given();
            old.any(|old| new.path.starts_with(old.path) && (old.change || !new.change))
        };
        let covers = |host: &str, port| before.sites.iter().any(|site| site.covers(host, port));
        let reaches = |site: &Site| {
            let ports = site.port.map_or(WEB_PORTS, |port| [port; 2]);
            ports.iter().all(|port| covers(&site.host, *port))
        };
        let internet = match (self.internet, before.internet) {
            (Internet::None, _) | (_, Internet::Public) => true,
            (Internet::Sites, Internet::Sites) => self.sites.iter().all(reaches),
            _ => false,
        };
        (before.commands || !self.commands) && internet && self.given().all(has)
    }

    /// Whether this folder is already one of the agent, for the same or for more.
    fn has(&self, given: &Given) -> bool {
        self.given()
            .any(|own| own.path == given.path && (own.change || !given.change))
    }
}

/// A folder as it was found. The sandbox gets exactly this one.
#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    pub path: PathBuf,
    pub change: bool,
    pub device: u64,
    pub inode: u64,
    /// The repositories in it that must stay as they are, although the agent may
    /// change the folder. One that it has made itself is not here.
    pub repos: Vec<Repo>,
}

/// The folders of an agent at one moment.
#[derive(Debug, Default, PartialEq)]
pub struct Folders {
    /// What a command gets. The working folder is the first. If this is empty, no
    /// command can run.
    pub usable: Vec<Checked>,
    /// The paths of the others, and why they are not there. Without the working
    /// folder it is only that one, because the others were not looked at.
    pub refused: Vec<(PathBuf, AccessError)>,
}

/// Why something cannot be allowed.
#[derive(Clone, Debug, PartialEq)]
pub struct AccessError {
    /// `sites`, `work_dir` or `folders`.
    pub field: &'static str,
    pub message: String,
}

impl AccessError {
    fn new(field: &'static str, message: impl Into<String>) -> AccessError {
        AccessError {
            field,
            message: message.into(),
        }
    }
}

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AccessError {}

/// What the agent may use now. A refusal is an `AgentError`.
pub async fn get(app: &App, agent_id: &str) -> anyhow::Result<Access> {
    let (config, agent_id) = (app.config.clone(), agent_id.to_owned());
    app.db.call(move |c| load(c, &config, &agent_id)).await
}

/// Whether commands of the agent could do more with this than with what it may use now.
pub(crate) async fn gives_commands_more(
    app: &App,
    agent_id: &str,
    new: &Access,
) -> anyhow::Result<bool> {
    let before = get(app, agent_id).await?;
    let new = with_whole_paths(&app.config, new.clone());
    Ok(new.commands && !new.is_within(&before))
}

/// Replaces what the agent may use, and returns it as it was stored. A refusal is
/// an `AgentError`.
///
/// A folder that stays as it was is not judged again, or a problem with it would
/// keep the operator from taking something else away. `usable_folders` does that. With
/// `look_again` and with commands, the folders that the agent may change are judged
/// like new ones, and the operator accepts the repositories that are there now.
pub async fn set(
    app: &App,
    agent_id: &str,
    access: Access,
    look_again: bool,
) -> anyhow::Result<Access> {
    replace(app, agent_id, Some(access), look_again).await
}

/// `set` with `look_again` and with what is stored, which stays as it is. Without
/// commands, it does nothing.
pub async fn look_again(app: &App, agent_id: &str) -> anyhow::Result<Access> {
    replace(app, agent_id, None, true).await
}

/// `set`, and without `access` it is what is stored.
async fn replace(
    app: &App,
    agent_id: &str,
    access: Option<Access>,
    look_again: bool,
) -> anyhow::Result<Access> {
    for _ in 0..MAX_TRIES {
        let saved = try_replace(app, agent_id, access.clone(), look_again).await?;
        if let Some(access) = saved {
            return Ok(access);
        }
    }
    Err(AgentError::AccessChanged.into())
}

/// `replace`, but it stores and returns nothing if another save has changed something
/// in the meantime. The other one may have found newer repositories.
async fn try_replace(
    app: &App,
    agent_id: &str,
    access: Option<Access>,
    look_again: bool,
) -> anyhow::Result<Option<Access>> {
    let (config, id) = (app.config.clone(), agent_id.to_owned());
    let is_given = access.is_some();
    let before = app.db.call(move |c| {
        check_active(c, &id)?;
        // Both at the same time, or a change between them would not be noticed.
        let access = access.map_or_else(|| load(c, &config, &id), Ok)?;
        Ok((stored(c, &id)?, access))
    });
    let (before, access) = before.await?;
    if !is_given && !access.commands {
        return Ok(Some(access));
    }
    let config = app.config.clone();
    // Not where the database is used, because a folder on another computer can take
    // very long to answer.
    let prepared = spawn_blocking(move || {
        let mut access = prepare(&config, before.as_ref(), access, look_again)?;
        let made = make_work_dir(&config, &mut access);
        let stays = |before: &Access| before.has(&access.work_folder());
        if look_again || !before.as_ref().is_some_and(stays) {
            made?;
        }
        Ok((before, access))
    });
    let (before, access) = prepared.await?.map_err(AgentError::Access)?;

    let (own, agent_id) = (app.clone(), agent_id.to_owned());
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            check_active(&transaction, &agent_id)?;
            if stored(&transaction, &agent_id)? != before {
                return Ok(None);
            }
            save(&transaction, &agent_id, &access)?;
            transaction.commit()?;
            own.events.send(Event::AgentChanged { agent_id });
            Ok(Some(access))
        })
        .await
}

fn check_active(c: &Connection, agent_id: &str) -> Result<(), AgentError> {
    match agent(c, agent_id)?.1.as_str() {
        "archived" => Err(AgentError::Archived),
        _ => Ok(()),
    }
}

/// `prepare` for an agent that does not exist yet.
pub(crate) async fn review(app: &App, access: Access) -> Result<Access, AgentError> {
    let config = app.config.clone();
    let prepared = spawn_blocking(move || prepare(&config, None, access, false)).await;
    Ok(prepared.map_err(anyhow::Error::from)??)
}

/// Applies the rules, those for the disk only to folders that are new compared to
/// `before`, or for `look_again`. Returns what `save` can store. The working folder
/// may be missing, because this creates nothing.
///
/// Repositories are only looked for with commands. Until then the agent can change
/// nothing, but the operator can, and it is their last state that counts.
fn prepare(
    config: &Config,
    before: Option<&Access>,
    access: Access,
    look_again: bool,
) -> Result<Access, AccessError> {
    check_sites(&access)?;
    let mut access = check_paths(config, access)?;
    // With Read, it cannot be changed as a whole.
    let wanted = |given: &Given| given.change && access.commands;
    let has = |given: &Given| before.is_some_and(|before| before.has(given));
    let is_kept = |given: &Given| has(given) && !(look_again && wanted(given));
    // Those that were found once are kept, also if they are not as they were: only the
    // operator can say whether that is right. They come first, so that a new folder is
    // the one that is too much.
    let mut repos = BTreeMap::new();
    let kept = access
        .given()
        .filter(|given| given.change && is_kept(given));
    for given in kept {
        let known = before.and_then(|before| before.repos.get(given.path));
        repos.extend(known.map(|known| (given.path.to_owned(), known.clone())));
    }
    for given in access.given() {
        if repos.contains_key(given.path) {
            continue;
        }
        let is_stored = has(&given);
        let given = Given { is_stored, ..given };
        let found = if is_kept(&given) {
            // This is the first look, but it never refuses anything.
            let there = wanted(&given) && matches!(look(config, &given), Ok(Some(_)));
            there
                .then(|| find_repos(config, &given, &repos).ok())
                .flatten()
        } else {
            let there = look(config, &given)?.is_some();
            if !there && given.path != access.work_dir {
                return Err(missing(config, &given));
            }
            if given.change {
                check_outside_git(config, &given)?;
            }
            let found = (there && wanted(&given)).then(|| find_repos(config, &given, &repos));
            found.transpose()?
        };
        repos.extend(found.map(|found| (given.path.to_owned(), found)));
    }
    access.repos = repos;
    Ok(access)
}

/// Creates the working folder if commands need it and it does not exist.
pub(crate) fn make_work_dir(config: &Config, access: &mut Access) -> Result<(), AccessError> {
    let given = access.work_folder();
    // Not behind a link, which would lead to somewhere else.
    if !access.commands || look(config, &given)?.is_some() {
        return Ok(());
    }
    let mut private = DirBuilder::new();
    let made = private.recursive(true).mode(0o700).create(given.path);
    made.map_err(|error| {
        let name = name(config, given.path);
        given.refuse(format!("{name} cannot be created: {error}."))
    })?;
    // Those of a folder that was there before are not forgotten.
    if !access.repos.contains_key(given.path) {
        let repos = find_repos(config, &given, &access.repos)?;
        access.repos.insert(access.work_dir.clone(), repos);
    }
    Ok(())
}

/// Stores what `review` or `prepare` has returned. The caller holds a transaction.
pub(crate) fn save(c: &Connection, agent_id: &str, access: &Access) -> Result<(), AgentError> {
    let work_dir = access.work_dir.to_str();
    c.execute(
        "INSERT OR REPLACE INTO access
             (agent_id, commands, internet, sites, work_dir, folders, repos, general)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            agent_id,
            access.commands,
            access.internet.name(),
            to_json(&access.sites)?,
            work_dir.context("a path that is not UTF-8")?,
            to_json(&access.folders)?,
            to_json(&access.repos)?,
            access.general,
        ],
    )?;
    Ok(())
}

fn to_json(value: &impl Serialize) -> anyhow::Result<String> {
    Ok(serde_json::to_string(value)?)
}

fn load(c: &Connection, config: &Config, agent_id: &str) -> anyhow::Result<Access> {
    let (name, _) = agent(c, agent_id)?;
    Ok(stored(c, agent_id)?.unwrap_or_else(|| Access {
        commands: false,
        internet: Internet::None,
        sites: Vec::new(),
        work_dir: config.home_dir.join("Agents").join(name),
        folders: Vec::new(),
        general: false,
        repos: BTreeMap::new(),
    }))
}

/// Whether the agent may add notes and files to General now. For a caller that holds the
/// transaction in which it does so.
pub(crate) fn may_add_to_general(c: &Connection, agent_id: &str) -> rusqlite::Result<bool> {
    let sql = "SELECT general FROM access WHERE agent_id = ?1";
    let general = c.query_row(sql, [agent_id], |row| row.get(0));
    Ok(general.optional()?.unwrap_or(false))
}

/// Nothing if the operator has never set it.
pub(crate) fn stored(c: &Connection, agent_id: &str) -> anyhow::Result<Option<Access>> {
    let stored = c
        .query_row(
            "SELECT commands, internet, sites, work_dir, folders, repos, general
             FROM access WHERE agent_id = ?1",
            [agent_id],
            |row| {
                let texts: [String; 4] = [row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?];
                Ok((row.get(0)?, row.get(1)?, row.get(6)?, texts))
            },
        )
        .optional()?;
    stored
        .map(|(commands, internet, general, texts)| {
            let [sites, work_dir, folders, repos] = texts;
            Ok(Access {
                commands,
                internet,
                sites: serde_json::from_str(&sites)?,
                work_dir: work_dir.into(),
                folders: serde_json::from_str(&folders)?,
                general,
                repos: serde_json::from_str(&repos)?,
            })
        })
        .transpose()
}

/// The name and the state of an agent.
fn agent(c: &Connection, id: &str) -> Result<(String, String), AgentError> {
    let sql = "SELECT name, state FROM agents WHERE id = ?1";
    c.query_row(sql, [id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?
        .ok_or(AgentError::NotFound)
}

/// What the browser gets.
#[derive(Serialize)]
pub(crate) struct Shown {
    /// Paths in the home folder begin with `~/`.
    #[serde(flatten)]
    access: Access,
    work_dir_has_files: bool,
    /// Why folders cannot be used now, by their paths as in `access`. As in `usable_folders`,
    /// but only what a glance can tell.
    folder_problems: BTreeMap<PathBuf, String>,
}

impl Shown {
    pub(crate) async fn new(app: &App, access: Access) -> anyhow::Result<Shown> {
        let config = app.config.clone();
        let shown = spawn_blocking(move || Shown::within(GLANCE_TIME, glance, &config, access));
        Ok(shown.await?)
    }

    /// `new`, with the time and the look at one folder as parameters, for a test.
    fn within(
        time: Duration,
        glance: fn(&Config, &Access, usize) -> Glance,
        config: &Arc<Config>,
        access: Access,
    ) -> Shown {
        let access = Arc::new(access);
        // Without commands, only the first one counts, for its files.
        let last = if access.commands {
            access.folders.len()
        } else {
            0
        };
        let glances = (0..=last).map(|number| {
            let (config, access) = (config.clone(), access.clone());
            move || glance(&config, &access, number)
        });
        let glances = all_within(time, glances);
        let mut folder_problems = BTreeMap::new();
        for (given, glance) in access.stored().zip(&glances) {
            let problem = match glance {
                Some(glance) => glance.problem.clone(),
                None if access.commands => Some(no_answer(config, &given)),
                None => None,
            };
            let path = shown(config, given.path);
            folder_problems.extend(problem.map(|problem| (path, problem.message)));
        }
        let mut access = Arc::unwrap_or_clone(access);
        access.work_dir = shown(config, &access.work_dir);
        for folder in &mut access.folders {
            folder.path = shown(config, &folder.path);
        }
        Shown {
            access,
            work_dir_has_files: glances[0].as_ref().is_some_and(|glance| glance.has_files),
            folder_problems,
        }
    }
}

/// What a moment is enough to find out about a folder.
struct Glance {
    /// Always nothing without commands, because only they use the folders.
    problem: Option<AccessError>,
    /// Only of the working folder.
    has_files: bool,
}

/// Looks at the folder with this number of `Access::stored`. That it is there, and that it
/// and its known repositories are the same ones, can be told at once, however large it is.
/// Only `usable_folders` and the button "Check folders again" look for repositories.
fn glance(config: &Config, access: &Access, number: usize) -> Glance {
    let mut folders = access.stored().skip(number);
    let given = folders.next().expect("a folder of this agent");
    let others = access.stored().take(number).map(|given| given.path);
    let check = || {
        check_path(config, &given, others)?;
        check_disk(config, access, &given, false)
    };
    Glance {
        problem: access.commands.then(check).and_then(Result::err),
        has_files: number == 0
            && match fs::read_dir(given.path) {
                Ok(mut files) => files.next().is_some(),
                // Something is there, and the operator has to know.
                Err(error) => error.kind() != ErrorKind::NotFound,
            },
    }
}

/// Does all of these at the same time, and gives up on those that take longer.
///
/// A disk that does not answer can hold a thread for ever. So these are threads of their
/// own: in the pool, they would sooner or later take the place of everything else.
fn all_within<T: Send + 'static>(
    time: Duration,
    looks: impl Iterator<Item = impl FnOnce() -> T + Send + 'static>,
) -> Vec<Option<T>> {
    let end = Instant::now() + time;
    let asked = looks.map(|look| {
        let (tell, answer) = mpsc::channel();
        // Fails if nobody waits any more.
        thread::spawn(move || tell.send(look()));
        answer
    });
    let asked: Vec<_> = asked.collect();
    let left = || end.saturating_duration_since(Instant::now());
    let answers = asked.iter().map(|answer| answer.recv_timeout(left()).ok());
    answers.collect()
}

/// A path as the operator would write it.
fn shown(config: &Config, path: &Path) -> PathBuf {
    match path.strip_prefix(&config.home_dir) {
        Ok(inside) => Path::new("~").join(inside),
        Err(_) => path.to_owned(),
    }
}

/// `shown` for a sentence. An agent chooses the names in the folders that it may change. A
/// path that can have one of these comes last in its sentence: however long it is, what the
/// app says is there before it.
fn name(config: &Config, path: &Path) -> String {
    quoted(shown(config, path).display())
}

/// What `shown` returns, or what the operator has typed, as a path from the root.
fn written_out(config: &Config, path: &Path) -> PathBuf {
    let home = [Some(Path::new("~")), config.home_link.as_deref()];
    let inside = home
        .into_iter()
        .flatten()
        .find_map(|home| path.strip_prefix(home).ok());
    let path = inside.map_or(path.to_owned(), |inside| config.home_dir.join(inside));
    // Without a slash at the end, for example.
    path.components().collect()
}

fn check_sites(access: &Access) -> Result<(), AccessError> {
    let problem = if access.sites.len() > MAX_SITES {
        "These are too many sites. Use 100 or fewer."
    } else if access.internet == Internet::Sites && access.sites.is_empty() {
        "Write at least one site, or choose another setting."
    } else {
        return Ok(());
    };
    Err(AccessError::new("sites", problem))
}

/// Applies the rules for a folder to each one as it is now. How many there may be is up
/// to `set`. One that is refused does not keep the others from being used, unless it is
/// the working folder. Nothing without commands, because only they use the folders. It
/// looks at the disk, so it is not for an async thread.
pub fn usable_folders(config: &Config, access: &Access) -> Folders {
    let mut folders = Folders::default();
    if !access.commands {
        return folders;
    }
    let access = with_whole_paths(config, access.clone());
    for given in access.stored() {
        let others = folders.usable.iter().map(|folder| folder.path.as_path());
        let checked = check_path(config, &given, others)
            .and_then(|()| check_disk(config, &access, &given, true));
        match checked {
            Ok(checked) => folders.usable.push(checked),
            Err(error) => folders.refused.push((given.path.to_owned(), error)),
        }
        // The working folder is the first one.
        if folders.usable.is_empty() {
            break;
        }
    }
    folders
}

/// Applies the rules for what is on the disk now to a folder of `access` that has
/// passed `check_path`. For `look_through` see `check_repos`.
fn check_disk(
    config: &Config,
    access: &Access,
    given: &Given,
    look_through: bool,
) -> Result<Checked, AccessError> {
    let folder = look(config, given)?.ok_or_else(|| missing(config, given))?;
    let data = folder.metadata();
    let data = data.map_err(|error| unusable(config, given, error))?;
    Ok(Checked {
        path: given.path.to_owned(),
        change: given.change,
        device: data.dev(),
        inode: data.ino(),
        repos: check_repos(config, given, &access.repos, look_through)?,
    })
}

/// Applies the rules that need only the paths of the folders, and returns it with
/// paths from the root.
fn check_paths(config: &Config, access: Access) -> Result<Access, AccessError> {
    if access.folders.len() > MAX_FOLDERS {
        let message = "These are too many folders. Use 20 or fewer.";
        return Err(AccessError::new("folders", message));
    }
    let access = with_whole_paths(config, access);
    let mut others: Vec<&Path> = Vec::new();
    for given in access.given() {
        check_path(config, &given, others.iter().copied())?;
        others.push(given.path);
    }
    Ok(access)
}

fn with_whole_paths(config: &Config, mut access: Access) -> Access {
    access.work_dir = written_out(config, &access.work_dir);
    for folder in &mut access.folders {
        folder.path = written_out(config, &folder.path);
    }
    access
}

/// Applies the rules that need only the path of a folder and those of the others.
fn check_path<'a>(
    config: &Config,
    given: &Given,
    mut others: impl Iterator<Item = &'a Path>,
) -> Result<(), AccessError> {
    let path = given.path;
    if let Some(problem) = closed(config, path) {
        return Err(given.refuse(problem));
    }
    let overlaps = |other: &&Path| path.starts_with(other) || other.starts_with(path);
    if let Some(other) = others.find(overlaps) {
        let (name, other_name) = (name(config, path), name(config, other));
        return Err(given.refuse(if other == path {
            format!("{name} is given twice. Give it only once.")
        } else {
            format!("{name} and {other_name} overlap. Give only one of them.")
        }));
    }
    Ok(())
}

fn missing(config: &Config, given: &Given) -> AccessError {
    let help = match (given.is_stored, given.field) {
        (false, _) => "",
        (true, "work_dir") => {
            " Press \"Check folders again\" in the settings of this agent to make a new, empty \
             one, or choose another folder."
        }
        (true, _) => " Put it back, or remove it in the settings of this agent.",
    };
    let name = name(config, given.path);
    given.refuse(format!("{name} does not exist.{help}"))
}

fn unusable(config: &Config, given: &Given, error: io::Error) -> AccessError {
    let name = name(config, given.path);
    given.refuse(format!("{name} cannot be opened: {error}."))
}

/// For the page, where the operator can change it.
fn no_answer(config: &Config, given: &Given) -> AccessError {
    let name = name(config, given.path);
    given.refuse(format!(
        "{name} does not answer. Its disk may be asleep or not connected, and this agent waits \
         for it. If it does not come back, choose another folder or remove this one."
    ))
}

/// Refuses a folder that an agent may change if programs are started from it, or from a
/// folder in it, by their name: the agent could put its own ones there, and they would run
/// outside of its sandbox. Such a folder counts also before it exists. The same goes for the
/// one with Obscura, which the operator may start, too, and which other agents use.
fn check_outside_path(config: &Config, given: &Given) -> Result<(), AccessError> {
    if !given.change {
        return Ok(());
    }
    let help = match given.field {
        "folders" => "Give it only with Read, or choose another folder.",
        _ => "Choose another folder.",
    };
    // The login of the operator may add this one, also if the app does not have it.
    let own = config.home_dir.join("bin");
    let mut dirs = config.path_dirs.iter().chain([&own]);
    let Some(dir) = dirs.find_map(|dir| held(dir, given.path)) else {
        // Where the links lead counts, and also if it is not there, or the agent could put its
        // own one there.
        let obscura = config.obscura_places();
        if obscura
            .iter()
            .all(|place| held(place, given.path).is_none())
        {
            return Ok(());
        }
        let name = name(config, given.path);
        return Err(given.refuse(format!(
            "{name} cannot be changed by an agent, because this app starts Obscura from it. {help}"
        )));
    };
    // The way there can lead through a link, and so through a name from an agent.
    let (from, exactly) = match dir == given.path {
        true => ("it", String::new()),
        false => {
            let exactly = format!(" The programs are started from {}.", name(config, &dir));
            ("a folder in it", exactly)
        }
    };
    let name = name(config, given.path);
    Err(given.refuse(format!(
        "{name} cannot be changed by an agent, because programs are started from {from} by their \
         name. {help}{exactly}"
    )))
}

/// Opens a folder that has passed `check_paths`, unless it does not exist, and
/// applies the rules for what it is now.
fn look(config: &Config, given: &Given) -> Result<Option<File>, AccessError> {
    check_outside_path(config, given)?;
    let path = given.path;
    let (folder, leads_to) = match open(path, libc::O_DIRECTORY) {
        Ok((folder, real)) => (Some(folder), real),
        Err(error) if error.kind() == ErrorKind::NotFound => (None, real(path)),
        Err(error) if error.kind() == ErrorKind::NotADirectory => {
            let name = name(config, path);
            return Err(given.refuse(format!("{name} is not a folder.")));
        }
        Err(error) => return Err(unusable(config, given, error)),
    };
    if leads_to != path {
        return Err(given.refuse(format!(
            "{} is or contains a link. Give the real folder. It leads to {}.",
            name(config, path),
            name(config, &leads_to)
        )));
    }
    if let Some(folder) = &folder {
        match contents(folder).join(".git").symlink_metadata() {
            Ok(git) if git.is_symlink() => return Err(linked_repo(config, given, path)),
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(unusable(config, given, error));
            }
            _ => {}
        }
    }
    Ok(folder)
}

/// `folder` has a `.git` that leads to somewhere else. An agent could put another
/// one in its place.
fn linked_repo(config: &Config, given: &Given, folder: &Path) -> AccessError {
    let help = match given.is_stored {
        true => "press \"Check folders again\" in the settings of this agent",
        false => "try again",
    };
    let name = name(config, folder);
    given.refuse(format!(
        "A .git that is a link cannot be protected, so this folder cannot be used. Remove the \
         link and {help}, or give another folder. The link is in {name}."
    ))
}

/// The known repositories of a folder that has passed `look`, from those of all folders.
/// They must be as they were found: an agent can move one away with the folder around it,
/// and would get at the programs that Git starts.
///
/// A folder that has not been looked through is refused. With `look_through`, that takes
/// longer, and the refusal says why it was not possible if that is still so.
fn check_repos(
    config: &Config,
    given: &Given,
    repos: &BTreeMap<PathBuf, Vec<Repo>>,
    look_through: bool,
) -> Result<Vec<Repo>, AccessError> {
    if !given.change {
        return Ok(Vec::new());
    }
    let again = "\"Check folders again\" in the settings of this agent";
    let Some(known) = repos.get(given.path) else {
        if look_through {
            find_repos(config, given, repos)?;
        }
        let name = name(config, given.path);
        return Err(given.refuse(format!(
            "{name} has not been looked through for Git repositories. Press {again}."
        )));
    };
    if let Some(repo) = known.iter().find(|repo| !is_there(repo)) {
        let name = name(config, &repo.path);
        return Err(given.refuse(format!(
            "A Git repository was moved or replaced. If that is right, press {again}. It is \
             {name}."
        )));
    }
    Ok(known.clone())
}

/// Whether it is still the same one, and no link leads there.
fn is_there(repo: &Repo) -> bool {
    let Ok((git, real)) = open(&repo.path, libc::O_NOFOLLOW) else {
        return false;
    };
    let same = |data: Metadata| !data.is_symlink() && data.ino() == repo.inode;
    real == repo.path && git.metadata().is_ok_and(same)
}

/// Whether Git keeps a repository right in this folder, whatever its name is. It asks
/// for the same three.
fn is_git_folder(folder: &Path) -> bool {
    let has = |name: &&str| folder.join(name).symlink_metadata().is_ok();
    ["HEAD", "objects", "refs"].iter().all(has)
}

/// Refuses a folder that an agent may change if it is such a folder or in one: Git
/// starts programs that are in there. `closed` does it for those called `.git`. The
/// message names the three, because such a folder does not look like a repository.
fn check_outside_git(config: &Config, given: &Given) -> Result<(), AccessError> {
    let git = given.path.ancestors().find(|folder| is_git_folder(folder));
    git.map_or(Ok(()), |git| {
        let (name, git) = (name(config, given.path), name(config, git));
        Err(given.refuse(format!(
            "{name} cannot be given with Read and change, because Git keeps a repository in {git}: \
             there are HEAD, objects and refs in it."
        )))
    })
}

/// Looks for repositories in a folder that has passed `look`. Does not follow links.
/// Refuses if they are too many together with those of the other folders.
fn find_repos(
    config: &Config,
    given: &Given,
    others: &BTreeMap<PathBuf, Vec<Repo>>,
) -> Result<Vec<Repo>, AccessError> {
    check_outside_git(config, given)?;
    let others = others.values().map(Vec::len).sum();
    find_repos_in(config, given, MAX_REPOS.saturating_sub(others), MAX_ENTRIES)
}

/// `find_repos`, with the limits as parameters. A test can be fast that way.
fn find_repos_in(
    config: &Config,
    given: &Given,
    max_repos: usize,
    max_entries: usize,
) -> Result<Vec<Repo>, AccessError> {
    let failed = |error| unusable(config, given, error);
    let mut repos = Vec::new();
    let mut entries = 0;
    let mut folders = vec![(given.path.to_owned(), 0)];
    while let Some((folder, level)) = folders.pop() {
        // Such a folder is protected as a whole, so there is nothing to look for in it.
        let is_git = is_git_folder(&folder);
        let git = match is_git {
            true => folder.clone(),
            false => folder.join(".git"),
        };
        match git.symlink_metadata() {
            Ok(data) if data.is_symlink() => return Err(linked_repo(config, given, &folder)),
            Ok(_) if git.to_str().is_none() => {
                let name = name(config, &git);
                return Err(given.refuse(format!(
                    "A Git repository cannot be protected, because its path is not valid UTF-8. \
                     It is {name}."
                )));
            }
            Ok(data) => repos.push(Repo {
                inode: data.ino(),
                path: git,
            }),
            Err(error) if is_out_of_reach(&folder, &error) => {}
            Err(error) => return Err(failed(error)),
        }
        if repos.len() > max_repos {
            let name = name(config, given.path);
            return Err(given.refuse(format!(
                "With {name}, the folders that this agent may change have more than 500 Git \
                 repositories. Give smaller or fewer folders, or give some of them only with Read."
            )));
        }
        if is_git || level == REPO_LEVELS {
            continue;
        }
        let list = match fs::read_dir(&folder) {
            Err(error) if is_out_of_reach(&folder, &error) => continue,
            list => list.map_err(failed)?,
        };
        for entry in list {
            let entry = entry.map_err(failed)?;
            entries += 1;
            if entries > max_entries {
                let name = name(config, given.path);
                return Err(given.refuse(format!(
                    "{name} has more than 200,000 files and folders to look through. Give a \
                     smaller folder."
                )));
            }
            // Every other folder counts, also a hidden one or one that a program
            // fills. Git works there as everywhere.
            if entry.file_name() != ".git" && entry.file_type().map_err(failed)?.is_dir() {
                folders.push((entry.path(), level + 1));
            }
        }
    }
    Ok(repos)
}

/// Whether a folder with this error is left out: it has just been removed, or it
/// belongs to somebody else, such as the data of a container, and the app cannot see
/// what is in it. An agent cannot list it either, but it can get at what it knows the
/// name of if the rights allow that (0711). A folder of the operator is not left out:
/// an agent runs as the same user, and could change the rights.
fn is_out_of_reach(folder: &Path, error: &io::Error) -> bool {
    // SAFETY: geteuid only returns a number and cannot fail.
    let me = unsafe { libc::geteuid() };
    let is_mine = |data: Metadata| data.uid() == me;
    match error.kind() {
        ErrorKind::NotFound => true,
        ErrorKind::PermissionDenied => !folder.symlink_metadata().is_ok_and(is_mine),
        _ => false,
    }
}

/// Opens a file or a folder, and says where it really is. Everything that is asked
/// about the open one is about this one, whatever its path leads to by then.
fn open(path: &Path, flags: i32) -> io::Result<(File, PathBuf)> {
    let mut options = OpenOptions::new();
    let opened = options.read(true).custom_flags(libc::O_PATH | flags);
    let opened = opened.open(path)?;
    let real = fs::read_link(contents(&opened))?;
    Ok((opened, real))
}

/// Every link on the way that a path takes, and at the end where it leads. The end
/// may not exist yet.
pub(crate) fn way(path: &Path) -> Vec<PathBuf> {
    let parts = |path: &Path| path.iter().rev().map(OsStr::to_owned).collect::<Vec<_>>();
    let mut left = parts(&std::path::absolute(path).unwrap_or(path.to_owned()));
    let mut found = Vec::new();
    let mut here = PathBuf::new();
    while let Some(part) = left.pop() {
        if part == ".." {
            here.pop();
            continue;
        }
        // The first part of a path from the root replaces what is there.
        here.push(part);
        if found.len() < MAX_LINKS
            && let Ok(target) = fs::read_link(&here)
        {
            found.push(here.clone());
            here.pop();
            left.extend(parts(&target));
        }
    }
    found.push(here);
    found
}

/// The path without links. Its end may not exist yet.
fn real(path: &Path) -> PathBuf {
    way(path).pop().unwrap_or_default()
}

/// The place on the way to `own` that is this folder or in it, if there is one. Who can
/// change a link decides where it leads, so each of them counts as well.
fn held(own: &Path, folder: &Path) -> Option<PathBuf> {
    way(own).into_iter().find(|there| there.starts_with(folder))
}

/// Why no agent may have the folder with this path, whatever is there.
fn closed(config: &Config, path: &Path) -> Option<String> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        let message = "Write the whole path of the folder, beginning with / or ~/ and without ..";
        return Some(message.to_owned());
    }
    if path
        .to_str()
        .is_none_or(|path| path.contains(char::is_control))
    {
        return Some("The path of a folder cannot have control characters.".to_owned());
    }

    let (home, name) = (&config.home_dir, name(config, path));
    if home.starts_with(path) {
        return Some(format!(
            "{name} has your home folder in it, with your keys and settings. Choose a folder in \
             your home folder."
        ));
    }
    let in_home = path.strip_prefix(home).ok();
    let first = in_home.and_then(|path| path.iter().next());
    if first.is_some_and(|first| first.as_encoded_bytes().starts_with(b".")) {
        return Some(format!(
            "{name} is not possible, because what begins with a dot in your home folder has keys \
             and settings."
        ));
    }

    // Git starts programs that are in there. Some disks ignore the case.
    if path.iter().any(|part| part.eq_ignore_ascii_case(".git")) {
        return Some(format!(
            "{name} cannot be given. The folder of a Git repository can, but not its .git."
        ));
    }

    let folders = [
        (&config.data_dir, "the data of this app"),
        (&config.agents_dir, "the files of the agents"),
        (&config.runtime_dir, "the connections of this app"),
    ];
    if let Some((_, what)) = folders.iter().find(|(own, _)| path.starts_with(real(own))) {
        return Some(format!("{name} belongs to {what}. Choose another folder."));
    }
    let programs = [
        (&config.self_bin, "the program of this app"),
        (&config.claude_bin, "the program of Claude Code"),
    ];
    let mut own = folders.iter().chain(&programs);
    if let Some((_, what)) = own.find(|(own, _)| held(own, path).is_some()) {
        return Some(format!("{name} has {what} in it. Choose another folder."));
    }

    is_system(home, path).then(|| {
        format!(
            "{name} belongs to the system. Choose a folder in your home folder or on another disk."
        )
    })
}

fn is_system(home: &Path, path: &Path) -> bool {
    let Some(Component::Normal(top)) = path.components().nth(1) else {
        return true;
    };
    // Such as the home folder of root.
    let around_home = home.starts_with(Path::new("/").join(top));
    if around_home && path.starts_with(home) {
        return false;
    }
    // Where disks are that somebody has plugged in.
    if path.starts_with("/run/media") {
        return false;
    }
    path == Path::new("/home")
        || SYSTEM.iter().any(|system| top == *system)
        || top.as_encoded_bytes().starts_with(b"lib")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn config(home: PathBuf) -> Config {
        Config {
            data_dir: home.join("data"),
            agents_dir: home.join("agents"),
            runtime_dir: home.join("run"),
            claude_bin: home.join("claude"),
            self_bin: home.join("ai-agent-manager"),
            tpm: PathBuf::new(),
            obscura_bin: None,
            stealth: false,
            home_link: None,
            path_dirs: Vec::new(),
            port: 0,
            allowed_hosts: Vec::new(),
            home_dir: home,
        }
    }

    /// Such as one on another computer that is gone.
    #[test]
    fn a_folder_that_does_not_answer_does_not_keep_the_page_waiting() {
        let tmp = TempDir::new().unwrap();
        let config = Arc::new(config(tmp.path().to_owned()));
        let [work_dir, away, there] = ["Work", "Away", "There"].map(|name| tmp.path().join(name));
        fs::create_dir_all(work_dir.join("file")).unwrap();
        fs::create_dir(&there).unwrap();
        let folder = |path| Folder {
            path,
            change: false,
        };
        let mut access = Access {
            commands: true,
            internet: Internet::None,
            sites: Vec::new(),
            work_dir: work_dir.clone(),
            folders: vec![folder(away), folder(there)],
            general: false,
            repos: BTreeMap::from([(work_dir, Vec::new())]),
        };
        type Look = fn(&Config, &Access, usize) -> Glance;
        let look = |glance: Look, access: &Access, seconds: u64| {
            let start = Instant::now();
            let time = Duration::from_secs(seconds);
            let shown = Shown::within(time, glance, &config, access.clone());
            // For all of them together. With more time, nobody should need it.
            assert!(start.elapsed() < Duration::from_secs(5));
            let problems = shown.folder_problems.into_iter();
            let problems = problems.map(|(path, problem)| (path.display().to_string(), problem));
            (shown.work_dir_has_files, problems.collect::<Vec<_>>())
        };
        let away_hangs = |config: &Config, access: &Access, number: usize| {
            if number == 1 {
                thread::sleep(Duration::from_secs(60));
            }
            glance(config, access, number)
        };
        let all_hang = |config: &Config, access: &Access, number: usize| {
            thread::sleep(Duration::from_secs(60));
            glance(config, access, number)
        };

        let no_answer = |path: &str| {
            let problem = format!(
                "\"{path}\" does not answer. Its disk may be asleep or not connected, and this \
                 agent waits for it. If it does not come back, choose another folder or remove \
                 this one."
            );
            (path.to_owned(), problem)
        };
        // Enough for those that answer, also if the computer is busy.
        let expected = (true, vec![no_answer("~/Away")]);
        assert_eq!(look(away_hangs, &access, 2), expected);
        // It is not said that a folder has files if nobody knows.
        let expected = (false, ["~/Away", "~/There", "~/Work"].map(no_answer).into());
        assert_eq!(look(all_hang, &access, 2), expected);
        // `set` refuses this one, but nobody knows what is in the database.
        let secret = tmp.path().join(".ssh");
        fs::create_dir(&secret).unwrap();
        access.folders = vec![folder(secret)];
        let (_, problems) = look(glance, &access, 30);
        let [(path, problem)] = &problems[..] else {
            panic!("{problems:?}");
        };
        assert_eq!(path, "~/.ssh");
        assert!(problem.contains("begins with a dot"), "{problem}");
        // Without commands, nothing waits for the other folders, not even the page.
        access.commands = false;
        assert_eq!(look(away_hangs, &access, 30), (true, Vec::new()));
        assert_eq!(look(all_hang, &access, 0), (false, Vec::new()));
    }

    #[test]
    fn a_folder_with_too_many_entries_is_not_looked_through() {
        let tmp = TempDir::new().unwrap();
        let config = config(tmp.path().to_owned());
        // Five entries: `a`, `b`, `file`, `.git` and `c`. What is in `c` is too deep.
        let folder = config.home_dir.join("Projects");
        fs::create_dir_all(folder.join("a/b/.git")).unwrap();
        fs::write(folder.join("a/file"), "").unwrap();
        fs::create_dir_all(folder.join("a/b/c/deep")).unwrap();
        let given = Given {
            field: "folders",
            path: &folder,
            change: true,
            is_stored: false,
        };
        let look = |max_entries| find_repos_in(&config, &given, 1, max_entries);

        let error = look(4).unwrap_err();

        assert_eq!(error.field, "folders");
        let expected = "\"~/Projects\" has more than 200,000 files and folders to look \
                        through. Give a smaller folder.";
        assert_eq!(error.message, expected);
        assert_eq!(look(5).unwrap()[0].path, folder.join("a/b/.git"));
    }
}
