//! The files of an agent, and those of General for all. The database has the list, and the
//! folder `files/` the contents.
//!
//! A save has three parts, so that a caller can put something else into its transaction:
//! `prepare` writes the new content next to the others, `store` changes the list, and
//! `finish` comes after the commit, in the same call of the database. A deletion is
//! `remove` and then `finish`. What was interrupted between them, `clean_up` finishes when
//! the app starts.

pub(crate) mod api;
mod contents;
mod kind;
mod view;

use std::fmt;
use std::fs::File;

use anyhow::Context;
use icu_normalizer::ComposingNormalizerBorrowed;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use tokio::sync::Semaphore;
use tokio::task::spawn_blocking;
use uuid::Uuid;

use crate::api::App;
use crate::documents::Outcome;
use crate::events::Event;
use crate::section::{self, Closed, Section, Writer};

use contents::{Contents, Part};
pub(crate) use kind::decode;
pub use kind::{Kind, image_type, kind_of, looks_like_a_key, to_text};
pub use view::View;
pub(crate) use view::{GENERAL, INSIDE, OWN, path_inside};

pub(crate) const MAX_SIZE: usize = 20 * 1024 * 1024;
const MAX_NAME_CHARS: usize = 100;
/// What the usual file systems take.
const MAX_NAME_BYTES: usize = 255;
/// How many files an agent can have saved last in one section.
const MAX_OF_AGENT: i64 = 200;

/// How many contents are looked through and written at a time, because each one can need
/// more memory than its size.
static PREPARING: Semaphore = Semaphore::const_new(2);

/// What `StoredFile::from_row` reads.
const COLUMNS: &str = "id, name, kind, size, secret, author, author_id,
                       ifnull((SELECT name FROM agents WHERE agents.id = files.author_id),
                              deleted_author || ' (deleted)'),
                       saved_at, converted, problem, content_id";
/// The files of a section, by the index that also has their names.
const IN_SECTION: &str = "ifnull(agent_id, '') = ifnull(?1, '')";
/// How a time is stored.
const TIME: &str = "%Y-%m-%dT%H:%M:%fZ";

#[derive(Debug, Serialize)]
pub struct StoredFile {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    /// Agents see only the name.
    pub secret: bool,
    /// Who saved it last: `agent` or `operator`.
    pub author: String,
    /// Which agent it was. Nothing for the operator, and for an agent that was deleted.
    pub author_id: Option<String>,
    /// For an agent that was deleted, it says so.
    pub author_name: Option<String>,
    pub saved_at: String,
    /// Nothing before somebody has read it, and for what needs no conversion.
    pub converted: Option<Converted>,
    /// Why there is no text, if the conversion failed.
    pub problem: Option<String>,
    /// The content is not in the folder, as after going back to an older copy.
    pub missing: bool,
    /// The name of the content in the folder. Another one after each save.
    #[serde(skip)]
    pub(crate) content_id: String,
}

/// How the conversion of a document ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Converted {
    Text,
    /// Only the first part of a long text.
    Cut,
    /// It has no text, as a scan.
    Empty,
    Failed,
}

impl FromSql for Converted {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Converted> {
        match value.as_str()? {
            "text" => Ok(Converted::Text),
            "cut" => Ok(Converted::Cut),
            "empty" => Ok(Converted::Empty),
            "failed" => Ok(Converted::Failed),
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

impl StoredFile {
    /// Does not look whether the content is there.
    fn from_row(row: &Row) -> rusqlite::Result<StoredFile> {
        Ok(StoredFile {
            id: row.get(0)?,
            name: row.get(1)?,
            kind: row.get(2)?,
            size: row.get::<_, i64>(3)? as u64,
            secret: row.get(4)?,
            author: row.get(5)?,
            author_id: row.get(6)?,
            author_name: row.get(7)?,
            saved_at: row.get(8)?,
            converted: row.get(9)?,
            problem: row.get(10)?,
            content_id: row.get(11)?,
            missing: false,
        })
    }
}

/// What somebody wants to save.
pub struct NewFile {
    pub name: String,
    pub content: Vec<u8>,
    /// What looks like a key is secret in any case.
    pub secret: bool,
    /// May take the place of the file with this name.
    pub replace: bool,
    /// With `replace`: the `saved_at` of the file that it is meant for. If another one was
    /// saved since, it is not replaced.
    pub seen: Option<String>,
    /// Also of one that is no text. Not for a text that an agent writes, which would
    /// hardly be meant to be an image from now on.
    pub over_other_kinds: bool,
}

/// Why a request about files is refused. It travels inside `anyhow::Error`.
#[derive(Debug)]
pub enum FileError {
    NoFile,
    NoAgent,
    Archived,
    /// The agent may not write in General.
    GeneralOff,
    NameTaken {
        /// Whether the operator saved the other file.
        by_operator: bool,
    },
    /// The agent wants to change a file of General that somebody else saved last.
    NotYours,
    /// The agent wants to replace a secret file.
    Secret,
    /// The agent wants to write a text over something else.
    NotText,
    TooMany,
    TooLarge,
    Invalid(String),
}

impl FileError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoFile | Self::NoAgent => "not_found",
            Self::Archived => "archived",
            Self::GeneralOff => "general_off",
            Self::NameTaken { .. } => "name_taken",
            Self::NotYours => "not_yours",
            Self::Secret => "secret",
            Self::NotText => "not_text",
            Self::TooMany => "too_many",
            Self::TooLarge => "too_large",
            Self::Invalid(_) => "invalid_file",
        }
    }
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoFile => "There is no such file.",
            Self::NoAgent => "There is no such agent.",
            Self::Archived => "Restore this agent before changing its files.",
            Self::GeneralOff => {
                "This agent may not add to General. The operator can allow it in Settings."
            }
            Self::NameTaken { .. } => "There is already a file with this name.",
            Self::NotYours => {
                "This file is not yours. In General, an agent can only replace what it saved \
                 last, and delete nothing. Use another name."
            }
            Self::Secret => "This file is secret. An agent cannot replace it. Use another name.",
            Self::NotText => {
                "This file is no text, so a text cannot take its place. Use another name."
            }
            Self::TooMany => "An agent can have at most 200 files that it saved last in a section.",
            Self::TooLarge => "A file can have at most 20 MB.",
            Self::Invalid(problem) => problem,
        })
    }
}

impl std::error::Error for FileError {}

/// A name is one line that a real file could have, too.
fn check_name(name: &str) -> Result<(), FileError> {
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    let turns = |c: char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let problem = if name.trim().is_empty() {
        "Give the file a name."
    } else if name.contains(breaks) {
        "The name of a file must be one line, without control characters."
    } else if name.contains(turns) {
        "The name of a file cannot contain signs that turn the direction of the text, because \
         they make it look like another name."
    } else if name.contains('/') || name == "." || name == ".." {
        "The name of a file cannot contain a slash, or be only one or two dots."
    } else if name.chars().count() > MAX_NAME_CHARS {
        "The name is too long. Use 100 characters or fewer."
    } else if name.len() > MAX_NAME_BYTES {
        "The name is too long. It can have at most 255 bytes, and letters with accents, \
         signs and emoji need two to four each."
    } else {
        return Ok(());
    };
    Err(FileError::Invalid(problem.to_owned()))
}

/// The form in which names are compared. Upper and lower case count as the same, and so do
/// the two ways to write a letter with an accent.
fn name_key(name: &str) -> String {
    let nfc = ComposingNormalizerBorrowed::new_nfc();
    // By way of the upper case, because some letters have two lower ones, as in Greek. The
    // other case of a letter can have its accents in another form.
    let folded = nfc.normalize(name).to_uppercase().to_lowercase();
    nfc.normalize(&folded).into_owned()
}

/// Whether both are the name of the same file.
pub(crate) fn is_same_name(one: &str, other: &str) -> bool {
    name_key(one) == name_key(other)
}

/// The files of a section, the one that was saved last first.
pub async fn list(app: &App, section: &Section) -> anyhow::Result<Vec<StoredFile>> {
    let (contents, section) = (Contents::of(&app.config), section.clone());
    app.db
        .call(move |c| {
            if let Some(agent_id) = section.agent_id() {
                section::agent_state(c, agent_id)?.ok_or(FileError::NoAgent)?;
            }
            let mut files: Vec<StoredFile> = c
                .prepare(&format!(
                    "SELECT {COLUMNS} FROM files WHERE {IN_SECTION}
                     ORDER BY saved_at DESC, rowid DESC"
                ))?
                .query_map([section.agent_id()], StoredFile::from_row)?
                .collect::<Result<_, _>>()?;
            for file in &mut files {
                file.missing = !contents.path(&file.content_id).exists();
            }
            Ok(files)
        })
        .await
}

/// Saves a file. Either all of it is saved or nothing.
pub async fn save(
    app: &App,
    section: &Section,
    writer: &Writer,
    new: NewFile,
) -> anyhow::Result<StoredFile> {
    let prepared = prepare(app, new).await?;
    let (own, section, writer) = (app.clone(), section.clone(), writer.clone());
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let file = store(&transaction, &section, &writer, &prepared)?;
            transaction.commit()?;
            finish(&own, c, &section, Done::Saved(prepared));
            announce(&own, &section);
            Ok(file)
        })
        .await
}

/// A file whose content is on the disk, and that no list has yet. If it is not used, its
/// content goes when this is dropped.
pub(crate) struct Prepared {
    name: String,
    name_key: String,
    kind: Kind,
    size: i64,
    secret: bool,
    replace: bool,
    seen: Option<String>,
    over_other_kinds: bool,
    content: Part,
}

/// The first part of a save: everything that does not need the database.
pub(crate) async fn prepare(app: &App, new: NewFile) -> anyhow::Result<Prepared> {
    check_name(&new.name)?;
    if new.content.len() > MAX_SIZE {
        return Err(FileError::TooLarge.into());
    }
    let contents = Contents::of(&app.config);
    let permit = PREPARING.acquire().await?;
    let prepare = move || {
        // Also until the end if nobody waits for it any more.
        let _permit = permit;
        Ok(Prepared {
            name_key: name_key(&new.name),
            kind: kind_of(&new.content),
            size: new.content.len() as i64,
            secret: new.secret || looks_like_a_key(&new.name, &new.content),
            replace: new.replace,
            seen: new.seen,
            over_other_kinds: new.over_other_kinds,
            content: contents.write(&new.content)?,
            name: new.name,
        })
    };
    spawn_blocking(prepare).await?
}

/// The second part: puts it in the list, if this writer may do so. The caller holds a
/// transaction. After the commit it calls `finish` and `announce`.
pub(crate) fn store(
    c: &Connection,
    section: &Section,
    writer: &Writer,
    new: &Prepared,
) -> anyhow::Result<StoredFile> {
    check_writable(c, section, writer)?;
    let old = by_key(c, section, &new.name_key)?;
    let (author, author_id) = writer.columns();
    let is_agent = author_id.is_some();
    if let Some(old) = &old {
        // First what an agent can never replace, so that it is not told how to.
        if is_agent && old.secret {
            return Err(FileError::Secret.into());
        }
        if is_agent && *section == Section::General && old.author_id.as_deref() != author_id {
            return Err(FileError::NotYours.into());
        }
        let is_meant = new.seen.as_ref().is_none_or(|seen| *seen == old.saved_at);
        if !new.replace || !is_meant {
            let by_operator = old.author == Writer::Operator.columns().0;
            return Err(FileError::NameTaken { by_operator }.into());
        }
        if is_agent && old.kind != Kind::Text && !new.over_other_kinds {
            return Err(FileError::NotText.into());
        }
    }
    if is_agent {
        let others: i64 = c.query_row(
            &format!(
                "SELECT count(*) FROM files
                 WHERE {IN_SECTION} AND author_id = ?2 AND name_key != ?3"
            ),
            params![section.agent_id(), author_id, new.name_key],
            |row| row.get(0),
        )?;
        if others >= MAX_OF_AGENT {
            return Err(FileError::TooMany.into());
        }
    }
    if let Some(old) = &old {
        note_removed(c, &old.content_id)?;
    }
    let secret = new.secret || old.as_ref().is_some_and(|old| old.secret);
    let (id, last_saved) = match old {
        Some(old) => (old.id, Some(old.saved_at)),
        None => (Uuid::new_v4().simple().to_string(), None),
    };
    // Later than the last time in any case, also if the clock was set back, because `seen`
    // tells two saves of a file apart by it.
    let file = c.query_row(
        &format!(
            "INSERT INTO files (id, agent_id, name, name_key, content_id, kind, size, secret,
                                author, author_id, saved_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                     max(strftime('{TIME}', 'now'),
                         ifnull(strftime('{TIME}', ?11, '+0.001 seconds'), '')))
             ON CONFLICT (id) DO UPDATE SET
                 name = excluded.name, content_id = excluded.content_id,
                 kind = excluded.kind, size = excluded.size, secret = excluded.secret,
                 author = excluded.author, author_id = excluded.author_id,
                 deleted_author = NULL,
                 saved_at = excluded.saved_at, converted = NULL, problem = NULL
             RETURNING {COLUMNS}"
        ),
        params![
            id,
            section.agent_id(),
            new.name,
            new.name_key,
            new.content.id,
            new.kind.name(),
            new.size,
            secret,
            author,
            author_id,
            last_saved
        ],
        StoredFile::from_row,
    )?;
    Ok(file)
}

/// Takes a file out of the list, if this writer may do so, and returns its name. For a
/// caller like that of `store`.
pub(crate) fn remove(c: &Connection, writer: &Writer, id: &str) -> anyhow::Result<String> {
    let section = section_of(c, id)?;
    check_writable(c, &section, writer)?;
    if section == Section::General && *writer != Writer::Operator {
        return Err(FileError::NotYours.into());
    }
    let sql = "DELETE FROM files WHERE id = ?1 RETURNING content_id, name";
    let (content_id, name): (String, String) =
        c.query_row(sql, [id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    note_removed(c, &content_id)?;
    Ok(name)
}

fn note_removed(c: &Connection, content_id: &str) -> anyhow::Result<()> {
    let sql = "INSERT INTO removed_contents (content_id) VALUES (?1)";
    c.execute(sql, [content_id])?;
    Ok(())
}

/// What was committed, for `finish`.
pub(crate) enum Done {
    Saved(Prepared),
    Deleted { name: String },
}

/// The last part of a save and of a deletion, after the commit and in the same call of the
/// database, so that nobody finds the list and the folder apart. It cannot fail, because
/// the change is made already: what does not work now is done at the next start.
pub(crate) fn finish(app: &App, c: &Connection, section: &Section, done: Done) {
    let contents = Contents::of(&app.config);
    // A command that runs keeps what was only replaced, but not what was deleted, nor what
    // turned out to be secret.
    let closed = match done {
        Done::Deleted { name } => Some(name),
        Done::Saved(new) => {
            if let Err(error) = new.content.keep() {
                eprintln!("cannot give a new content its name: {error}");
            }
            new.secret.then_some(new.name)
        }
    };
    if let Some(name) = closed
        && let Err(error) = view::forget(&contents, section, &name)
    {
        eprintln!("cannot take a file from the commands: {error}");
    }
    remove_noted(app, c);
}

/// Removes the contents that no file has any more. For after a commit, as `finish`.
pub(crate) fn remove_noted(app: &App, c: &Connection) {
    if let Err(error) = Contents::of(&app.config).remove_noted(c) {
        eprintln!("cannot remove the old content of a file: {error:#}");
    }
}

/// On the thread that makes the change, as for notes.
pub(crate) fn announce(app: &App, section: &Section) {
    app.events.send(Event::FileChanged {
        agent_id: section.agent_id().map(str::to_owned),
    });
}

/// Deletes a file for the operator.
pub async fn delete(app: &App, id: &str) -> anyhow::Result<()> {
    let (own, id) = (app.clone(), id.to_owned());
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let section = section_of(&transaction, &id)?;
            let name = remove(&transaction, &Writer::Operator, &id)?;
            transaction.commit()?;
            finish(&own, c, &section, Done::Deleted { name });
            announce(&own, &section);
            Ok(())
        })
        .await
}

/// Sets or removes the mark as secret, which only the operator does.
pub async fn set_secret(app: &App, id: &str, secret: bool) -> anyhow::Result<StoredFile> {
    let (own, id) = (app.clone(), id.to_owned());
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let section = section_of(&transaction, &id)?;
            check_writable(&transaction, &section, &Writer::Operator)?;
            let mut file = transaction.query_row(
                &format!(
                    "UPDATE files SET secret = ?1, converted = iif(?1, NULL, converted),
                                      problem = iif(?1, NULL, problem)
                     WHERE id = ?2 RETURNING {COLUMNS}"
                ),
                params![secret, id],
                StoredFile::from_row,
            )?;
            transaction.commit()?;
            let contents = Contents::of(&own.config);
            if secret {
                if let Err(error) = contents.remove_text(&file.content_id) {
                    eprintln!("cannot remove the text of a file that is secret now: {error}");
                }
                if let Err(error) = view::forget(&contents, &section, &file.name) {
                    eprintln!("cannot take a file that is secret now from the commands: {error}");
                }
            }
            file.missing = !contents.path(&file.content_id).exists();
            announce(&own, &section);
            Ok(file)
        })
        .await
}

/// The file with this name for an agent, and its open content at the same moment. A later
/// change does not reach the open file. There is none for a file that is secret or whose
/// content is missing.
pub async fn open(
    app: &App,
    section: &Section,
    name: &str,
) -> anyhow::Result<(StoredFile, Option<File>)> {
    let (contents, section) = (Contents::of(&app.config), section.clone());
    let name = name.to_owned();
    app.db
        .call(move |c| {
            let mut file = find(c, &section, &name)?;
            let content = contents.open(&file.content_id)?;
            file.missing = content.is_none();
            let content = content.filter(|_| !file.secret);
            Ok((file, content))
        })
        .await
}

/// The text that this content was converted to, if it was. Nothing if it is secret, or if no
/// file has it any more.
pub(crate) async fn open_text(app: &App, content_id: &str) -> anyhow::Result<Option<File>> {
    let (contents, content_id) = (Contents::of(&app.config), content_id.to_owned());
    app.db
        .call(move |c| match is_open_to_agents(c, &content_id)? {
            true => contents.open_text(&content_id),
            false => Ok(None),
        })
        .await
}

/// Whether what an agent has read of this content is still that of a file, and not secret.
pub(crate) async fn may_still_be_read(app: &App, content_id: &str) -> anyhow::Result<bool> {
    let content_id = content_id.to_owned();
    app.db
        .call(move |c| Ok(is_open_to_agents(c, &content_id)?))
        .await
}

fn is_open_to_agents(c: &Connection, content_id: &str) -> rusqlite::Result<bool> {
    let sql = "SELECT count(*) FROM files WHERE content_id = ?1 AND secret = 0";
    c.query_row(sql, [content_id], |row| row.get(0))
}

/// Keeps what has become of a document, so that it is converted only once. Not if it is
/// secret by now, or if no file has this content any more.
pub(crate) async fn keep_outcome(
    app: &App,
    content_id: &str,
    outcome: &Outcome,
) -> anyhow::Result<()> {
    let (converted, text, problem) = match outcome {
        Outcome::Text { text, cut: false } => ("text", Some(text), None),
        Outcome::Text { text, cut: true } => ("cut", Some(text), None),
        Outcome::Empty => ("empty", None, None),
        Outcome::Failed(problem) => ("failed", None, Some(problem.clone())),
    };
    let contents = Contents::of(&app.config);
    let text = match text.cloned() {
        // Not where the database is used, because it can be long.
        Some(text) => Some(spawn_blocking(move || contents.write(text.as_bytes())).await??),
        None => None,
    };
    let (own, content_id) = (app.clone(), content_id.to_owned());
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !is_open_to_agents(&transaction, &content_id)? {
                return Ok(());
            }
            // First, because the list must not promise a text that is not there.
            if let Some(text) = text {
                let kept = text.keep_as_text_of(&content_id);
                kept.context("cannot keep the text of a document")?;
            }
            let agent_id: Option<String> = transaction.query_row(
                "UPDATE files SET converted = ?1, problem = ?2 WHERE content_id = ?3
                 RETURNING agent_id",
                params![converted, problem, content_id],
                |row| row.get(0),
            )?;
            transaction.commit()?;
            announce(&own, &agent_id.map_or(Section::General, Section::Agent));
            Ok(())
        })
        .await
}

/// The name of a file and its open content for the operator, who also gets a secret one.
async fn download(app: &App, id: &str) -> anyhow::Result<(String, Option<File>)> {
    let (contents, id) = (Contents::of(&app.config), id.to_owned());
    app.db
        .call(move |c| {
            let sql = "SELECT name, content_id FROM files WHERE id = ?1";
            let found = c.query_row(sql, [id], |row| Ok((row.get(0)?, row.get(1)?)));
            let (name, content_id): (String, String) =
                found.optional()?.ok_or(FileError::NoFile)?;
            Ok((name, contents.open(&content_id)?))
        })
        .await
}

/// The file with this name in a section. Does not look whether its content is there.
pub(crate) fn find(c: &Connection, section: &Section, name: &str) -> anyhow::Result<StoredFile> {
    by_key(c, section, &name_key(name))?.ok_or_else(|| FileError::NoFile.into())
}

fn by_key(
    c: &Connection,
    section: &Section,
    name_key: &str,
) -> rusqlite::Result<Option<StoredFile>> {
    c.query_row(
        &format!("SELECT {COLUMNS} FROM files WHERE {IN_SECTION} AND name_key = ?2"),
        params![section.agent_id(), name_key],
        StoredFile::from_row,
    )
    .optional()
}

fn section_of(c: &Connection, id: &str) -> anyhow::Result<Section> {
    let sql = "SELECT agent_id FROM files WHERE id = ?1";
    let agent_id: Option<Option<String>> = c.query_row(sql, [id], |row| row.get(0)).optional()?;
    let agent_id = agent_id.ok_or(FileError::NoFile)?;
    Ok(agent_id.map_or(Section::General, Section::Agent))
}

fn check_writable(c: &Connection, section: &Section, writer: &Writer) -> anyhow::Result<()> {
    section::check_writable(c, section, writer)?.map_err(|closed| {
        let refusal = match closed {
            Closed::NoAgent => FileError::NoAgent,
            Closed::Archived => FileError::Archived,
            Closed::GeneralOff => FileError::GeneralOff,
        };
        refusal.into()
    })
}

/// Finishes the saves and deletions that an earlier run of the app has begun. Only before
/// the app serves, because it takes a content that is being saved for one that was left.
pub async fn clean_up(app: &App) -> anyhow::Result<()> {
    let contents = Contents::of(&app.config);
    app.db.call(move |c| contents.clean_up(c)).await
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::db::Db;

    #[test]
    fn a_name_is_the_same_in_every_spelling() {
        for same in [
            &["Año.txt", "AN\u{303}O.TXT", "an\u{303}o.txt"][..],
            &["οδός", "ΟΔΌΣ", "οδο\u{301}σ"],
            // Letters with two marks. Of these, one form has only the small letter and one
            // mark in it, and the other two capital letters.
            &["J\u{323}\u{30c}", "j\u{30c}\u{323}", "\u{1f0}\u{323}"],
            &[
                "\u{1fb4}",
                "\u{3b1}\u{345}\u{301}",
                "\u{3b1}\u{301}\u{345}",
                "ΆΙ",
            ],
        ] {
            for name in same {
                assert_eq!(name_key(name), name_key(same[0]), "{name}");
            }
        }
        for (one, other) in [("año", "ano"), ("a.txt", "a .txt"), ("a", "а")] {
            assert_ne!(name_key(one), name_key(other));
        }
    }

    #[tokio::test]
    async fn an_agent_deletes_only_in_its_own_section() {
        let tmp = TempDir::new().unwrap();
        let rows = "INSERT INTO agents VALUES ('a1', 'helper', '', '', 'active', ''),
                                              ('a2', 'other', '', '', 'active', '');
                    INSERT INTO access VALUES ('a1', 0, 'none', '[]', '', '[]', '{}', 1);
                    INSERT INTO files (id, agent_id, name, name_key, content_id, kind, size,
                                       secret, author, author_id, saved_at)
                    VALUES ('f1', 'a1', 'a', 'a', 'c1', 'text', 1, 0, 'operator', NULL, ''),
                           ('f2', 'a2', 'a', 'a', 'c2', 'text', 1, 0, 'agent', 'a2', ''),
                           ('f3', NULL, 'a', 'a', 'c3', 'text', 1, 0, 'agent', 'a1', '');";
        let check = move |c: &mut Connection| {
            c.execute_batch(rows)?;
            let mine = Writer::Agent("a1".to_owned());
            let refused = |id| {
                let error = remove(c, &mine, id).unwrap_err();
                error.downcast::<FileError>().unwrap()
            };
            assert!(matches!(refused("f2"), FileError::NoAgent));
            // Its own one as well, with its switch on.
            assert!(matches!(refused("f3"), FileError::NotYours));
            assert!(matches!(refused("none"), FileError::NoFile));

            remove(c, &mine, "f1")?;
            remove(c, &Writer::Operator, "f3")?;

            let ids = |sql: &str| -> rusqlite::Result<Vec<String>> {
                c.prepare(sql)?.query_map([], |row| row.get(0))?.collect()
            };
            assert_eq!(ids("SELECT id FROM files")?, ["f2"]);
            let noted = ids("SELECT content_id FROM removed_contents ORDER BY 1")?;
            assert_eq!(noted, ["c1", "c3"]);
            Ok(())
        };
        let db = Db::open(&tmp.path().join("manager.db")).unwrap();
        db.call(check).await.unwrap();
    }
}
