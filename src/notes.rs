//! What agents and the operator write down, for one agent or in General for all.

use std::fmt;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::api::App;
use crate::db::empty_wal;
use crate::events::Event;
use crate::section::{self, Closed, Section, Writer};

pub(crate) const MAX_BODY_CHARS: usize = 4000;
const MAX_PAGE: u32 = 200;

/// What `Note::from_row` reads.
const COLUMNS: &str = "id, author, author_id,
                       ifnull((SELECT name FROM agents WHERE agents.id = notes.author_id),
                              deleted_author || ' (deleted)'),
                       body, mark, marked_by, marked_at, created_at";
/// The time now, as it is stored.
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%SZ', 'now')";

#[derive(Debug, Serialize)]
pub struct Note {
    pub id: String,
    /// `agent` or `operator`.
    pub author: String,
    /// Which agent it was. Nothing for the operator, and for an agent that was deleted.
    pub author_id: Option<String>,
    /// For an agent that was deleted, it says so.
    pub author_name: Option<String>,
    pub body: String,
    pub mark: Option<Mark>,
    /// `agent` or `operator`, if there is a mark.
    pub marked_by: Option<String>,
    /// Missing also for marks from before the app kept the time.
    pub marked_at: Option<String>,
    pub created_at: String,
}

/// Why a note does not hold.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mark {
    /// It was true, but something has changed.
    Outdated,
    /// It never was true.
    Wrong,
}

impl Mark {
    /// As it is stored.
    fn name(self) -> &'static str {
        match self {
            Mark::Outdated => "outdated",
            Mark::Wrong => "wrong",
        }
    }
}

impl FromSql for Mark {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Mark> {
        let name = value.as_str()?;
        [Mark::Outdated, Mark::Wrong]
            .into_iter()
            .find(|mark| mark.name() == name)
            .ok_or(FromSqlError::InvalidType)
    }
}

impl Note {
    fn from_row(row: &Row) -> rusqlite::Result<Note> {
        Ok(Note {
            id: row.get(0)?,
            author: row.get(1)?,
            author_id: row.get(2)?,
            author_name: row.get(3)?,
            body: row.get(4)?,
            mark: row.get(5)?,
            marked_by: row.get(6)?,
            marked_at: row.get(7)?,
            created_at: row.get(8)?,
        })
    }
}

/// Why a request about notes is refused. It travels inside `anyhow::Error`.
#[derive(Debug)]
pub enum NoteError {
    NoAgent,
    NoNote,
    Archived,
    /// The agent wants to mark a note of General that somebody else wrote.
    NotYours,
    /// The agent may not write in General.
    GeneralOff,
    TooLong,
    Invalid(String),
}

impl NoteError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoAgent | Self::NoNote => "not_found",
            Self::Archived => "archived",
            Self::NotYours => "not_yours",
            Self::GeneralOff => "general_off",
            Self::TooLong | Self::Invalid(_) => "invalid_note",
        }
    }
}

impl fmt::Display for NoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAgent => f.write_str("There is no such agent."),
            Self::NoNote => f.write_str("There is no such note."),
            Self::Archived => f.write_str("Restore this agent before changing its notes."),
            Self::NotYours => {
                f.write_str("This note is not yours. Only the operator or its author can mark it.")
            }
            Self::GeneralOff => f.write_str(
                "This agent may not add to General. The operator can allow it in Settings.",
            ),
            Self::TooLong => f.write_str("The note is too long. Use 4,000 characters or fewer."),
            Self::Invalid(problem) => f.write_str(problem),
        }
    }
}

impl std::error::Error for NoteError {}

/// The text of a note as it is kept, whoever writes it. Browsers and texts from Windows have
/// other line breaks.
pub(crate) fn checked_body(body: &str) -> Result<String, NoteError> {
    let body = body.replace("\r\n", "\n").replace('\r', "\n");
    let is_control = |c: char| c.is_control() && !matches!(c, '\n' | '\t');
    let problem = if body.trim().is_empty() {
        "Write something in the note."
    } else if body.chars().count() > MAX_BODY_CHARS {
        return Err(NoteError::TooLong);
    } else if body.contains(is_control) {
        "A note cannot have control characters, besides line breaks and tabs."
    } else {
        return Ok(body);
    };
    Err(NoteError::Invalid(problem.to_owned()))
}

/// Adds a note of the operator.
pub async fn add(app: &App, section: &Section, body: &str) -> anyhow::Result<Note> {
    let text = checked_body(body)?;
    let (own, section) = (app.clone(), section.clone());
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let note = insert(&transaction, &section, &Writer::Operator, &text)?;
            transaction.commit()?;
            announce(&own, &section);
            Ok(note)
        })
        .await
}

/// Adds a note, if this writer may add one there. The caller has checked the body and
/// holds a transaction, and announces the note once it is committed.
pub(crate) fn insert(
    c: &Connection,
    section: &Section,
    writer: &Writer,
    body: &str,
) -> anyhow::Result<Note> {
    check_writable(c, section, writer)?;
    let (author, author_id) = writer.columns();
    let note = c.query_row(
        &format!(
            "INSERT INTO notes (id, agent_id, author, author_id, body, created_at)
             VALUES (lower(hex(randomblob(16))), ?1, ?2, ?3, ?4, {NOW}) RETURNING {COLUMNS}"
        ),
        params![section.agent_id(), author, author_id, body],
        Note::from_row,
    )?;
    Ok(note)
}

/// A request does this on the thread that makes the change, because the request may
/// have been dropped by the time that it is made.
pub(crate) fn announce(app: &App, section: &Section) {
    app.events.send(Event::NoteChanged {
        agent_id: section.agent_id().map(str::to_owned),
    });
}

/// The notes of a section, newest first, starting after the note `before`.
pub async fn list(
    app: &App,
    section: &Section,
    before: Option<&str>,
    limit: u32,
) -> anyhow::Result<Vec<Note>> {
    let (notes, _) = page(app, section, false, before, limit).await?;
    Ok(notes)
}

/// What `list` returns, and how many notes there are without the limit. With
/// `operator_first`, those of the operator come before all others.
pub(crate) async fn page(
    app: &App,
    section: &Section,
    operator_first: bool,
    before: Option<&str>,
    limit: u32,
) -> anyhow::Result<(Vec<Note>, usize)> {
    if !(1..=MAX_PAGE).contains(&limit) {
        return Err(NoteError::Invalid("The limit must be from 1 to 200.".to_owned()).into());
    }
    let section = section.clone();
    let before = before.map(str::to_owned);
    app.db
        .call(move |c| {
            let agent_id = section.agent_id();
            if let Some(agent_id) = agent_id {
                section::agent_state(c, agent_id)?.ok_or(NoteError::NoAgent)?;
            }
            if let Some(id) = &before {
                let is_there = "SELECT 1 FROM notes WHERE id = ?1 AND agent_id IS ?2";
                if !c.prepare(is_there)?.exists(params![id, agent_id])? {
                    return Err(NoteError::NoNote.into());
                }
            }
            // Notes of the same second keep the order in which they were added.
            let (place, order) = match operator_first {
                true => (
                    "author = 'operator', created_at, rowid",
                    "author = 'operator' DESC, created_at DESC, rowid DESC",
                ),
                false => ("created_at, rowid", "created_at DESC, rowid DESC"),
            };
            let chosen = format!(
                "agent_id IS ?1
                 AND (?2 IS NULL OR ({place}) < (SELECT {place} FROM notes WHERE id = ?2))"
            );
            let total: i64 = c.query_row(
                &format!("SELECT count(*) FROM notes WHERE {chosen}"),
                params![agent_id, before],
                |row| row.get(0),
            )?;
            let notes = c
                .prepare(&format!(
                    "SELECT {COLUMNS} FROM notes WHERE {chosen} ORDER BY {order} LIMIT ?3"
                ))?
                .query_map(params![agent_id, before, limit], Note::from_row)?
                .collect::<Result<_, _>>()?;
            Ok((notes, total as usize))
        })
        .await
}

/// Gives a note this mark instead of the one that it has, or none. `now` is for an
/// outdated note, and becomes a new note of the operator. Either all of this is
/// saved or nothing.
pub async fn mark(
    app: &App,
    note_id: &str,
    mark: Option<Mark>,
    now: Option<&str>,
) -> anyhow::Result<Note> {
    if now.is_some() && mark != Some(Mark::Outdated) {
        let problem = "Only an outdated note can say how it is now.";
        return Err(NoteError::Invalid(problem.to_owned()).into());
    }
    let now = now.map(checked_body).transpose()?;
    let (own, note_id) = (app.clone(), note_id.to_owned());
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let section = section_of(&transaction, &note_id)?;
            check_writable(&transaction, &section, &Writer::Operator)?;
            let note = set_mark(&transaction, &note_id, mark, "operator")?;
            if let Some(now) = now {
                insert(&transaction, &section, &Writer::Operator, &now)?;
            }
            transaction.commit()?;
            announce(&own, &section);
            Ok(note)
        })
        .await
}

/// Marks a note as outdated for this agent, unless it has a mark already. In its own
/// section it can be every note, and in General, with its switch on, one that it wrote.
/// Returns the note, where it is, and whether it was changed. For a caller like that of
/// `insert`.
pub(crate) fn outdate(
    c: &Connection,
    agent_id: &str,
    note_id: &str,
) -> anyhow::Result<(Note, Section, bool)> {
    let section = section_of(c, note_id)?;
    if section.agent_id().is_some_and(|id| id != agent_id) {
        return Err(NoteError::NoNote.into());
    }
    let note = c.query_row(
        &format!("SELECT {COLUMNS} FROM notes WHERE id = ?1"),
        [note_id],
        Note::from_row,
    )?;
    if section == Section::General && note.author_id.as_deref() != Some(agent_id) {
        return Err(NoteError::NotYours.into());
    }
    check_writable(c, &section, &Writer::Agent(agent_id.to_owned()))?;
    if note.mark.is_some() {
        return Ok((note, section, false));
    }
    let note = set_mark(c, note_id, Some(Mark::Outdated), "agent")?;
    Ok((note, section, true))
}

fn set_mark(c: &Connection, note_id: &str, mark: Option<Mark>, by: &str) -> anyhow::Result<Note> {
    let note = c.query_row(
        &format!(
            "UPDATE notes SET mark = ?1, marked_by = iif(?1 IS NULL, NULL, ?2),
                              marked_at = iif(?1 IS NULL, NULL, {NOW})
             WHERE id = ?3 RETURNING {COLUMNS}"
        ),
        params![mark.map(Mark::name), by, note_id],
        Note::from_row,
    )?;
    Ok(note)
}

/// Deletes a note. Its text is then not in the files of the database either.
pub async fn delete(app: &App, note_id: &str) -> anyhow::Result<()> {
    let (own, note_id) = (app.clone(), note_id.to_owned());
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let section = section_of(&transaction, &note_id)?;
            check_writable(&transaction, &section, &Writer::Operator)?;
            transaction.execute("DELETE FROM notes WHERE id = ?1", [&note_id])?;
            transaction.commit()?;
            announce(&own, &section);
            empty_wal(c, "a note");
            Ok(())
        })
        .await
}

pub(crate) fn section_of(c: &Connection, note_id: &str) -> anyhow::Result<Section> {
    let sql = "SELECT agent_id FROM notes WHERE id = ?1";
    let agent_id: Option<Option<String>> =
        c.query_row(sql, [note_id], |row| row.get(0)).optional()?;
    let agent_id = agent_id.ok_or(NoteError::NoNote)?;
    Ok(agent_id.map_or(Section::General, Section::Agent))
}

fn check_writable(c: &Connection, section: &Section, writer: &Writer) -> anyhow::Result<()> {
    section::check_writable(c, section, writer)?.map_err(|closed| {
        let refusal = match closed {
            Closed::NoAgent => NoteError::NoAgent,
            Closed::Archived => NoteError::Archived,
            Closed::GeneralOff => NoteError::GeneralOff,
        };
        refusal.into()
    })
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::db::Db;

    /// A database with two agents, of which the second has never been allowed anything.
    async fn database(tmp: &TempDir) -> Db {
        let db = Db::open(&tmp.path().join("manager.db")).unwrap();
        let agents = "INSERT INTO agents VALUES
                          ('a1', 'helper', '', '', 'active', '2026-12-26T00:00:00Z'),
                          ('a2', 'other', '', '', 'active', '2026-12-26T00:00:00Z');
                      INSERT INTO access VALUES ('a1', 0, 'none', '[]', '', '[]', '{}', 0);";
        db.call(move |c| Ok(c.execute_batch(agents)?))
            .await
            .unwrap();
        db
    }

    fn agent(id: &str) -> Writer {
        Writer::Agent(id.to_owned())
    }

    /// Turns the switch of the first agent on or off.
    fn allow(c: &Connection, general: bool) {
        c.execute("UPDATE access SET general = ?1", [general])
            .unwrap();
    }

    #[track_caller]
    fn assert_refused<T: std::fmt::Debug>(done: anyhow::Result<T>, code: &str, message: &str) {
        let error = done.unwrap_err();
        assert_eq!(error.to_string(), message);
        let refusal = error.downcast::<NoteError>().unwrap();
        assert_eq!(refusal.code(), code);
    }

    const GENERAL_OFF: &str =
        "This agent may not add to General. The operator can allow it in Settings.";
    const NOT_YOURS: &str = "This note is not yours. Only the operator or its author can mark it.";
    const NO_NOTE: &str = "There is no such note.";

    #[tokio::test]
    async fn an_agent_writes_in_general_only_with_its_switch() {
        let tmp = TempDir::new().unwrap();
        let check = |c: &mut Connection| {
            let count = || {
                let sql = "SELECT count(*) FROM notes WHERE agent_id IS NULL";
                c.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap()
            };
            let add = |writer: &Writer| insert(c, &Section::General, writer, "Ours.");
            for id in ["a1", "a2"] {
                assert_refused(add(&agent(id)), "general_off", GENERAL_OFF);
            }
            assert_eq!(count(), 0);
            // Its own section does not need it.
            let own = insert(c, &Section::Agent("a1".into()), &agent("a1"), "Mine.")?;
            assert_eq!(own.author_name.as_deref(), Some("helper"));

            allow(c, true);
            let note = add(&agent("a1"))?;
            assert_eq!(note.author, "agent");
            assert_eq!(note.author_id.as_deref(), Some("a1"));
            assert_eq!(note.author_name.as_deref(), Some("helper"));
            assert_refused(add(&agent("a2")), "general_off", GENERAL_OFF);

            // From the next call on. What is there stays.
            allow(c, false);
            assert_refused(add(&agent("a1")), "general_off", GENERAL_OFF);
            assert_eq!(count(), 1);
            let note = add(&Writer::Operator)?;
            assert_eq!((&*note.author, note.author_id), ("operator", None));

            allow(c, true);
            c.execute("UPDATE agents SET state = 'archived'", [])?;
            let archived = "Restore this agent before changing its notes.";
            assert_refused(add(&agent("a1")), "archived", archived);
            add(&Writer::Operator)?;
            Ok(())
        };
        database(&tmp).await.call(check).await.unwrap();
    }

    #[tokio::test]
    async fn an_agent_never_writes_in_the_section_of_another() {
        let tmp = TempDir::new().unwrap();
        let check = |c: &mut Connection| {
            let theirs = Section::Agent("a2".into());
            let add = |writer| insert(c, &theirs, &writer, "It is so.");
            assert_refused(add(agent("a1")), "not_found", "There is no such agent.");
            add(agent("a2"))?;
            add(Writer::Operator)?;
            let sql = "SELECT count(*) FROM notes";
            let count: i64 = c.query_row(sql, [], |row| row.get(0))?;
            assert_eq!(count, 2);
            Ok(())
        };
        database(&tmp).await.call(check).await.unwrap();
    }

    #[tokio::test]
    async fn an_agent_marks_only_its_own_notes_in_general() {
        let tmp = TempDir::new().unwrap();
        let check = |c: &mut Connection| {
            allow(c, true);
            let add = |section: Section, writer| insert(c, &section, &writer, "It is so.");
            let mine = add(Section::General, agent("a1"))?.id;
            let theirs = add(Section::General, Writer::Operator)?.id;
            let foreign = add(Section::Agent("a2".into()), agent("a2"))?.id;
            let marks = || {
                let sql = "SELECT count(*) FROM notes WHERE mark IS NOT NULL";
                c.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap()
            };

            assert_refused(outdate(c, "a1", &theirs), "not_yours", NOT_YOURS);
            assert_refused(outdate(c, "a2", &mine), "not_yours", NOT_YOURS);
            assert_refused(outdate(c, "a1", &foreign), "not_found", NO_NOTE);
            assert_refused(outdate(c, "a1", "none"), "not_found", NO_NOTE);
            // Marking is writing, too.
            allow(c, false);
            assert_refused(outdate(c, "a1", &mine), "general_off", GENERAL_OFF);
            assert_eq!(marks(), 0);

            allow(c, true);
            let (note, section, changed) = outdate(c, "a1", &mine)?;
            assert_eq!(
                (note.mark, section),
                (Some(Mark::Outdated), Section::General)
            );
            assert_eq!(note.marked_by.as_deref(), Some("agent"));
            assert_eq!(note.author_name.as_deref(), Some("helper"));
            assert!(changed);
            let (_, section, changed) = outdate(c, "a1", &mine)?;
            assert_eq!((section, changed), (Section::General, false));
            assert_eq!(marks(), 1);
            Ok(())
        };
        database(&tmp).await.call(check).await.unwrap();
    }
}
