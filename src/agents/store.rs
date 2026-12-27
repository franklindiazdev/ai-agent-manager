//! The agents the app manages: rows in the database, files in the agents folder.
//!
//! People write files in that folder by hand, so nothing there is replaced
//! unless the operator has seen what it holds.
//!
//! Every operation runs inside `Db::call`: on a blocking thread, and one at a
//! time.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::access::{self, Access, AccessError};
use crate::agents::role_file::{
    MAX_BYTES, MAX_NAME_CHARS, RoleError, RoleFile, check_name, content_hash,
};
use crate::api::App;
use crate::events::Event;

const DIFFERENT_NAMES: &str = "The file name and the agent name are different.";
/// How many links `resolve_links` follows before it takes them for a loop.
const MAX_LINKS: usize = 40;

#[derive(Debug, Serialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub description: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub body: String,
    pub state: String,
    pub role_hash: String,
    pub changed_outside: bool,
    /// Why the agent cannot be read. Then its other fields are empty.
    pub problem: Option<String>,
}

#[derive(Deserialize)]
pub struct AgentEdit {
    pub description: String,
    pub model: Option<String>,
    /// `None` if the edit does not name it, and then it stays as it is. A page
    /// from before an update of the app does not know this field.
    #[serde(default, deserialize_with = "named")]
    pub effort: Option<Option<String>>,
    pub body: String,
    pub seen_hash: String,
}

/// Keeps a field that is null apart from one that is not there.
fn named<'de, D: Deserializer<'de>>(field: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(field).map(Some)
}

/// A file in the agents folder that the app does not manage.
#[derive(Debug, Serialize)]
pub struct Importable {
    pub file: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub reason: Option<String>,
}

/// The fields of a file that an `AgentEdit` can change.
#[derive(Debug, Serialize)]
pub struct RoleFields {
    pub description: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub body: String,
}

/// Who already has a name.
#[derive(Debug)]
pub enum Holder {
    Active,
    Archived,
    /// The file that would be the agent's own, by its name in the folder.
    File(String),
    /// Another file whose header declares the name.
    Header(String),
}

#[derive(Debug)]
pub enum AgentError {
    NotFound,
    NameTaken(Holder),
    /// The file as it is now, with its fields, or why it is not this agent.
    ChangedOutside {
        current: String,
        hash: String,
        role: Result<Box<RoleFields>, RoleError>,
    },
    Archived,
    NotArchived,
    /// It is archived, but a reply or a command of it has not ended yet.
    Busy,
    Role(RoleError),
    /// What it was to be allowed.
    Access(AccessError),
    /// What it may use was changed again and again while it was to be saved.
    AccessChanged,
    Io(String),
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("There is no such agent."),
            Self::NameTaken(Holder::Active) => {
                f.write_str("An agent with this name already exists.")
            }
            Self::NameTaken(Holder::Archived) => {
                f.write_str("An archived agent has this name. Restore it, or choose another name.")
            }
            Self::NameTaken(Holder::File(file)) => write!(
                f,
                "The file {file} in the agents folder already has this name. Import it, or \
                 choose another name."
            ),
            Self::NameTaken(Holder::Header(file)) => write!(
                f,
                "The file {file} in the agents folder already uses this name. Change the name \
                 in that file, or choose another name."
            ),
            Self::ChangedOutside { .. } => f.write_str(
                "The file was changed outside the app. Compare the texts and save again.",
            ),
            Self::Archived => f.write_str("Restore this agent before editing it."),
            Self::NotArchived => f.write_str("Archive this agent before deleting it."),
            Self::Busy => f.write_str("This agent is still stopping. Try again in a moment."),
            Self::Role(error) => error.fmt(f),
            Self::Access(error) => error.fmt(f),
            Self::AccessChanged => f.write_str(
                "The settings of this agent were changed at the same time. Look at them, and \
                 save again.",
            ),
            Self::Io(problem) => write!(f, "A file or database operation failed: {problem}"),
        }
    }
}

impl std::error::Error for AgentError {}

impl From<RoleError> for AgentError {
    fn from(error: RoleError) -> AgentError {
        AgentError::Role(error)
    }
}

impl From<AccessError> for AgentError {
    fn from(error: AccessError) -> AgentError {
        AgentError::Access(error)
    }
}

impl From<rusqlite::Error> for AgentError {
    fn from(error: rusqlite::Error) -> AgentError {
        AgentError::Io(error.to_string())
    }
}

impl From<anyhow::Error> for AgentError {
    fn from(error: anyhow::Error) -> AgentError {
        AgentError::Io(format!("{error:#}"))
    }
}

/// An agent as the database has it.
pub(super) struct Stored {
    id: String,
    pub(super) name: String,
    role_text: String,
    role_hash: String,
    pub(super) state: String,
}

const SELECT: &str = "SELECT id, name, role_text, role_hash, state FROM agents";

impl Stored {
    fn from_row(row: &Row) -> rusqlite::Result<Stored> {
        Ok(Stored {
            id: row.get(0)?,
            name: row.get(1)?,
            role_text: row.get(2)?,
            role_hash: row.get(3)?,
            state: row.get(4)?,
        })
    }

    /// The fields come from the stored text, so that they match `role_hash`. An
    /// agent that cannot be read is one too, or it would hide all the others.
    fn into_agent(self, dir: &Path) -> Agent {
        let file = read_file(&file_path(dir, &self.name));
        let (role, role_hash, changed_outside) = match parse_own(&self.role_text, &self.name) {
            Ok(role) => {
                let changed_outside = match &file {
                    Ok(Some(text)) => content_hash(text) != self.role_hash,
                    Ok(None) => false,
                    // What cannot be read cannot be said to be the same.
                    Err(_) => true,
                };
                (Ok(role), self.role_hash, changed_outside)
            }
            // The operator may have corrected the file, which the agent answers
            // with. The next save corrects the stored text.
            Err(error) => match file {
                Ok(Some(text)) => (parse_own(&text, &self.name), content_hash(&text), false),
                _ => (Err(error), self.role_hash, false),
            },
        };
        let (role, problem) = match role {
            Ok(role) => (Some(role), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let (description, model, effort, body) = role.map_or_else(Default::default, |role| {
            (role.description, role.model, role.effort, role.body)
        });
        Agent {
            id: self.id,
            name: self.name,
            description,
            model,
            effort,
            body,
            state: self.state,
            role_hash,
            changed_outside,
            problem,
        }
    }
}

/// Runs `f` with the database and the agents folder.
pub(super) async fn run<T: Send + 'static>(
    app: &App,
    f: impl FnOnce(&mut Connection, &Path) -> Result<T, AgentError> + Send + 'static,
) -> Result<T, AgentError> {
    let dir = app.config.agents_dir.clone();
    app.db.call(move |c| Ok(f(c, &dir))).await?
}

/// `run` for an operation that changes an agent, which is then announced.
async fn change(
    app: &App,
    f: impl FnOnce(&mut Connection, &Path) -> Result<Agent, AgentError> + Send + 'static,
) -> Result<Agent, AgentError> {
    let agent = run(app, f).await?;
    app.events.send(Event::AgentChanged {
        agent_id: agent.id.clone(),
    });
    Ok(agent)
}

pub async fn list(app: &App) -> Result<Vec<Agent>, AgentError> {
    run(app, |c, dir| {
        let stored = c
            .prepare(&format!("{SELECT} ORDER BY name"))?
            .query_map([], Stored::from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(stored
            .into_iter()
            .map(|stored| stored.into_agent(dir))
            .collect())
    })
    .await
}

/// The `.md` files of the agents folder that no agent uses, with the reason
/// for those that cannot be imported.
pub async fn importable(app: &App) -> Result<Vec<Importable>, AgentError> {
    run(app, |c, dir| {
        let managed = c
            .prepare("SELECT name FROM agents")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<HashSet<_>, _>>()?;
        let mut found = Vec::new();
        for path in markdown_files(dir)? {
            let stem = path.file_stem().and_then(|stem| stem.to_str());
            if !stem.is_some_and(|stem| managed.contains(stem)) {
                found.push(inspect(&path));
            }
        }
        found.sort_by(|a, b| a.file.cmp(&b.file));
        Ok(found)
    })
    .await
}

/// The `.md` files directly in the agents folder, which may not exist yet.
fn markdown_files(dir: &Path) -> Result<Vec<PathBuf>, AgentError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_error(dir, error)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(|error| io_error(dir, error))?.path();
        if path.extension().is_some_and(|extension| extension == "md") && !path.is_dir() {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// The agent a file declares, or why there is none to read.
fn parse_file(path: &Path) -> Result<RoleFile, String> {
    // Looked at before reading, so that a huge file is never read.
    if fs::metadata(path).is_ok_and(|data| data.is_file() && data.len() > MAX_BYTES as u64) {
        return Err(RoleError::TooLarge.to_string());
    }
    match read_file(path) {
        Ok(Some(text)) => RoleFile::parse(&text).map_err(|error| error.to_string()),
        Ok(None) => Err("This link points to a file that does not exist.".to_owned()),
        Err(error) => Err(format!("This file cannot be read: {error}")),
    }
}

/// Claude Code goes by the name in the header, so no other file may declare
/// it. Files that cannot be read as agents do not count.
fn check_headers(dir: &Path, name: &str) -> Result<(), AgentError> {
    let own = file_path(dir, name);
    let other = markdown_files(dir)?
        .into_iter()
        .find(|path| *path != own && parse_file(path).is_ok_and(|role| role.name == name));
    match other {
        Some(path) => Err(AgentError::NameTaken(Holder::Header(file_name(&path)))),
        None => Ok(()),
    }
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

fn inspect(path: &Path) -> Importable {
    let mut found = Importable {
        file: file_name(path),
        name: None,
        description: None,
        reason: None,
    };
    match parse_file(path) {
        Ok(role) => {
            if path
                .file_stem()
                .is_none_or(|stem| stem != role.name.as_str())
            {
                found.reason = Some(DIFFERENT_NAMES.to_owned());
            }
            found.name = Some(role.name);
            found.description = Some(role.description);
        }
        Err(reason) => found.reason = Some(reason),
    }
    found
}

/// The name or, if it is taken, the first of `name-2`, `name-3` and so on that is
/// not. Only for a valid name. Nothing is reserved, so `create` checks again.
pub async fn free_name(app: &App, name: &str) -> Result<String, AgentError> {
    let name = name.to_owned();
    run(app, move |c, dir| {
        let mut free = name.clone();
        let mut number = 1;
        while is_taken(c, dir, &free)? {
            number += 1;
            free = numbered(&name, number);
        }
        Ok(free)
    })
    .await
}

/// Whether `create` would refuse the name because someone has it.
fn is_taken(c: &Connection, dir: &Path, name: &str) -> Result<bool, AgentError> {
    // Anything counts, also a link that leads nowhere.
    if file_path(dir, name).symlink_metadata().is_ok() {
        return Ok(true);
    }
    match check_free(c, name).and_then(|()| check_headers(dir, name)) {
        Ok(()) => Ok(false),
        Err(AgentError::NameTaken(_)) => Ok(true),
        Err(error) => Err(error),
    }
}

/// A valid name with a number, which is again a valid name.
fn numbered(name: &str, number: usize) -> String {
    let suffix = format!("-{number}");
    let room = MAX_NAME_CHARS - suffix.len();
    let name = name.get(..room).unwrap_or(name).trim_end_matches('-');
    format!("{name}{suffix}")
}

/// Writes the file of a new agent. It never replaces a file.
pub async fn create(app: &App, role: RoleFile) -> Result<Agent, AgentError> {
    create_with(app, role, None).await
}

/// `create`, with what `access::review` has returned. Without it, the agent may use
/// nothing.
pub async fn create_with(
    app: &App,
    role: RoleFile,
    access: Option<Access>,
) -> Result<Agent, AgentError> {
    role.validate()?;
    let config = app.config.clone();
    change(app, move |c, dir| {
        check_free(c, &role.name)?;
        let text = role.render();
        check_headers(dir, &role.name)?;
        let path = file_path(dir, &role.name);
        create_dir(dir)?;
        write_new(&path, &text).map_err(|error| match error.kind() {
            ErrorKind::AlreadyExists => AgentError::NameTaken(Holder::File(file_name(&path))),
            _ => io_error(&path, error),
        })?;
        let allow = |c: &Connection, id: &str| match access {
            Some(mut access) => {
                access::make_work_dir(&config, &mut access)?;
                access::save(c, id, &access)
            }
            None => Ok(()),
        };
        insert(c, dir, &role.name, &text, allow).inspect_err(|_| {
            // Without its row, the file would only be in the way.
            let _ = fs::remove_file(&path);
        })
    })
    .await
}

/// Starts to manage a file of the agents folder, without writing to it.
pub async fn import(app: &App, name: &str) -> Result<Agent, AgentError> {
    check_name(name)?;
    let name = name.to_owned();
    change(app, move |c, dir| {
        check_free(c, &name)?;
        let path = file_path(dir, &name);
        let text = read_file(&path)
            .map_err(|error| io_error(&path, error))?
            .ok_or(AgentError::NotFound)?;
        if RoleFile::parse(&text)?.name != name {
            return Err(RoleError::BadHeader(DIFFERENT_NAMES.to_owned()).into());
        }
        check_headers(dir, &name)?;
        insert(c, dir, &name, &text, |_, _| Ok(()))
    })
    .await
}

/// Applies the edit to the file as it is now, if that is what the operator has
/// seen. A missing file is written again from the stored text.
pub async fn update(app: &App, id: &str, edit: AgentEdit) -> Result<Agent, AgentError> {
    let id = id.to_owned();
    change(app, move |c, dir| {
        let stored = find(c, &id)?;
        if stored.state == "archived" {
            return Err(AgentError::Archived);
        }
        let named = file_path(dir, &stored.name);
        let path = resolve_links(&named).map_err(|error| io_error(&named, error))?;
        let current = read_file(&path).map_err(|error| io_error(&path, error))?;
        if let Some(current) = &current {
            check_seen(current, &edit.seen_hash, &stored.name)?;
        }

        let base = current.as_deref().unwrap_or(&stored.role_text);
        let mut role = parse_own(base, &stored.name)?;
        role.description = edit.description;
        role.model = edit.model;
        if let Some(effort) = edit.effort {
            role.effort = effort;
        }
        role.body = edit.body;
        role.validate()?;
        let text = role.render();

        match &current {
            Some(current) if *current == text => {}
            Some(current) => replace(&path, &text, &content_hash(current), &stored.name)?,
            None => {
                create_dir(dir)?;
                write_new(&path, &text).map_err(|error| io_error(&path, error))?;
            }
        }
        c.execute(
            "UPDATE agents SET role_text = ?1, role_hash = ?2 WHERE id = ?3",
            params![text, content_hash(&text), id],
        )?;
        Ok(find(c, &id)?.into_agent(dir))
    })
    .await
}

/// Archiving and restoring leave the file as it is. An archived agent stops
/// what it is doing.
pub async fn set_archived(app: &App, id: &str, archived: bool) -> Result<Agent, AgentError> {
    let (id, chats) = (id.to_owned(), app.chats.clone());
    let state = if archived { "archived" } else { "active" };
    change(app, move |c, dir| {
        c.execute(
            "UPDATE agents SET state = ?1 WHERE id = ?2",
            params![state, id],
        )?;
        if archived {
            // Here, because nothing can keep this from happening once the agent
            // is archived, such as a request that is given up.
            chats.stop_agent(&id);
        }
        Ok(find(c, &id)?.into_agent(dir))
    })
    .await
}

pub async fn get(app: &App, id: &str) -> Result<Agent, AgentError> {
    let id = id.to_owned();
    run(app, move |c, dir| Ok(find(c, &id)?.into_agent(dir))).await
}

/// The role as the file has it now, or as last saved if the file is missing.
pub async fn role_for_turn(app: &App, id: &str) -> Result<RoleFile, AgentError> {
    let id = id.to_owned();
    run(app, move |c, dir| {
        let stored = find(c, &id)?;
        let path = file_path(dir, &stored.name);
        let text = read_file(&path).map_err(|error| io_error(&path, error))?;
        let text = text.as_deref().unwrap_or(&stored.role_text);
        Ok(parse_own(text, &stored.name)?)
    })
    .await
}

pub(super) fn find(c: &Connection, id: &str) -> Result<Stored, AgentError> {
    c.query_row(&format!("{SELECT} WHERE id = ?1"), [id], Stored::from_row)
        .optional()?
        .ok_or(AgentError::NotFound)
}

/// Refuses a name that an agent already has, archived or not.
fn check_free(c: &Connection, name: &str) -> Result<(), AgentError> {
    let state: Option<String> = c
        .query_row("SELECT state FROM agents WHERE name = ?1", [name], |row| {
            row.get(0)
        })
        .optional()?;
    match state.as_deref() {
        None => Ok(()),
        Some("archived") => Err(AgentError::NameTaken(Holder::Archived)),
        Some(_) => Err(AgentError::NameTaken(Holder::Active)),
    }
}

/// Leaves no row if it fails. `finish` can store more about the agent with this id.
fn insert(
    c: &mut Connection,
    dir: &Path,
    name: &str,
    text: &str,
    finish: impl FnOnce(&Connection, &str) -> Result<(), AgentError>,
) -> Result<Agent, AgentError> {
    let c = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let id: String = c.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
    c.execute(
        "INSERT INTO agents (id, name, role_text, role_hash, state, created_at)
         VALUES (?1, ?2, ?3, ?4, 'active', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))",
        params![id, name, text, content_hash(text)],
    )?;
    finish(&c, &id)?;
    let agent = find(&c, &id)?.into_agent(dir);
    c.commit()?;
    Ok(agent)
}

/// Parses the text of the agent called `name`. An agent keeps its name, so a
/// file that now declares another one is refused.
fn parse_own(text: &str, name: &str) -> Result<RoleFile, RoleError> {
    let role = RoleFile::parse(text)?;
    if role.name != name {
        let problem = format!("the name must stay {name}, the same as the file name.");
        return Err(RoleError::BadHeader(problem));
    }
    Ok(role)
}

/// Only for a name that `RoleFile` has validated.
pub(super) fn file_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.md"))
}

pub(super) fn io_error(path: &Path, error: io::Error) -> AgentError {
    AgentError::Io(format!("{}: {error}", path.display()))
}

/// The text of a file, or `None` if there is none.
fn read_file(path: &Path) -> io::Result<Option<String>> {
    match fs::metadata(path) {
        // Reading a pipe or a device could wait for ever.
        Ok(data) if !data.is_file() => Err(io::Error::new(
            ErrorKind::InvalidInput,
            "it is not a regular file",
        )),
        Ok(_) => fs::read_to_string(path).map(Some),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The file that `path` stands for, which may not exist yet.
fn resolve_links(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_owned();
    for _ in 0..MAX_LINKS {
        if !path.is_symlink() {
            return Ok(path);
        }
        let target = fs::read_link(&path)?;
        path.pop();
        path.push(target);
    }
    Err(io::Error::other("too many symbolic links"))
}

fn create_dir(dir: &Path) -> Result<(), AgentError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|error| io_error(dir, error))
}

/// Creates a private file, and fails if anything already has its name.
fn write_new(path: &Path, text: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .inspect_err(|_| {
            let _ = fs::remove_file(path);
        })
}

/// Holds an edit of the agent called `name` if its file has another text than
/// the operator has seen.
fn check_seen(current: &str, seen_hash: &str, name: &str) -> Result<(), AgentError> {
    let hash = content_hash(current);
    if hash == seen_hash {
        return Ok(());
    }
    let role = parse_own(current, name).map(|role| {
        Box::new(RoleFields {
            description: role.description,
            model: role.model,
            effort: role.effort,
            body: role.body,
        })
    });
    Err(AgentError::ChangedOutside {
        current: current.to_owned(),
        hash,
        role,
    })
}

/// Replaces the file of the agent called `name` in one step, if it still holds
/// what `seen_hash` stands for. The new file keeps the mode of the old one.
fn replace(path: &Path, text: &str, seen_hash: &str, name: &str) -> Result<(), AgentError> {
    let mode: Permissions = fs::metadata(path)
        .map_err(|error| io_error(path, error))?
        .permissions();
    // Not `.md`, so that it is never taken for an agent. Always another name, so
    // that one that was left behind is not in the way.
    let mut temporary = path.as_os_str().to_owned();
    let random = Uuid::new_v4().simple().to_string();
    temporary.push(format!(".{}.tmp", &random[..8]));
    let temporary = PathBuf::from(temporary);
    write_new(&temporary, text).map_err(|error| io_error(&temporary, error))?;

    let renamed = (|| {
        fs::set_permissions(&temporary, mode).map_err(|error| io_error(&temporary, error))?;
        // Looked at again, as late as possible.
        if let Some(current) = read_file(path).map_err(|error| io_error(path, error))? {
            check_seen(&current, seen_hash, name)?;
        }
        fs::rename(&temporary, path).map_err(|error| io_error(path, error))
    })();
    if renamed.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    renamed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_made_while_saving_is_not_replaced() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("helper.md");
        fs::write(&path, "changed meanwhile").unwrap();

        let result = replace(&path, "new", &content_hash("as it was read"), "helper");

        assert!(matches!(result, Err(AgentError::ChangedOutside { .. })));
        assert_eq!(fs::read_to_string(&path).unwrap(), "changed meanwhile");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_leftover_of_an_earlier_save_does_not_block_the_next() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("helper.md");
        fs::write(&path, "old").unwrap();
        // After a restart of the computer, a process can have the same id again.
        let leftover = format!("helper.md.{}.tmp", std::process::id());
        fs::write(dir.path().join(leftover), "half").unwrap();

        for text in ["new", "newer"] {
            let seen = content_hash(&fs::read_to_string(&path).unwrap());
            replace(&path, text, &seen, "helper").unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
