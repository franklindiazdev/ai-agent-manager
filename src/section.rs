//! Where notes and files belong, and who writes them.

use rusqlite::{Connection, OptionalExtension};

use crate::access;

/// Where a note or a file belongs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    /// Of the agent with this id.
    Agent(String),
    /// For all agents. It belongs to none.
    General,
}

impl Section {
    /// What the column `agent_id` has.
    pub fn agent_id(&self) -> Option<&str> {
        match self {
            Section::Agent(id) => Some(id),
            Section::General => None,
        }
    }
}

/// Who writes. Of an agent, its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Writer {
    Operator,
    Agent(String),
}

impl Writer {
    /// What the columns `author` and `author_id` have.
    pub(crate) fn columns(&self) -> (&'static str, Option<&str>) {
        match self {
            Writer::Operator => ("operator", None),
            Writer::Agent(id) => ("agent", Some(id)),
        }
    }
}

/// Why somebody may not write in a section. Notes and files say it in their own words.
#[derive(Debug, PartialEq)]
pub(crate) enum Closed {
    NoAgent,
    Archived,
    /// The agent may not write in General.
    GeneralOff,
}

/// The section of an archived agent can only be read, and it writes nothing itself. An
/// agent writes only in its own section and, with its switch on, in General. For a caller
/// that holds the transaction in which something is written.
pub(crate) fn check_writable(
    c: &Connection,
    section: &Section,
    writer: &Writer,
) -> rusqlite::Result<Result<(), Closed>> {
    let (_, writer_id) = writer.columns();
    let Some(agent_id) = section.agent_id().or(writer_id) else {
        return Ok(Ok(()));
    };
    if writer_id.is_some_and(|writer_id| writer_id != agent_id) {
        return Ok(Err(Closed::NoAgent));
    }
    Ok(match agent_state(c, agent_id)?.as_deref() {
        None => Err(Closed::NoAgent),
        Some("archived") => Err(Closed::Archived),
        _ if *section == Section::General && !access::may_add_to_general(c, agent_id)? => {
            Err(Closed::GeneralOff)
        }
        _ => Ok(()),
    })
}

/// Nothing if there is no such agent.
pub(crate) fn agent_state(c: &Connection, agent_id: &str) -> rusqlite::Result<Option<String>> {
    let sql = "SELECT state FROM agents WHERE id = ?1";
    c.query_row(sql, [agent_id], |row| row.get(0)).optional()
}
