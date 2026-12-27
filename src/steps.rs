//! The steps of a reply: the commands that the agent ran, the pages that it read
//! and its searches. Each one is stored before it begins, and the browsers are
//! told of every change.
//!
//! A step has a place in the text of its reply. While that is written, it counts
//! in the preview, and afterwards in the complete text.

use std::collections::HashMap;
use std::slice;
use std::time::Instant;

use anyhow::{Context, ensure};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, Params, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::App;
use crate::chat::Running;
use crate::claude::prompt::SEARCH;
use crate::events::Event;
pub use crate::sandbox::Visit;
use crate::ssh::Use;

const MAX_TITLE_CHARS: usize = 200;
/// What `Step::from_row` reads.
const COLUMNS: &str = "id, kind, place, input, state, exit_code, reason, created_at, started_at,
                       duration_ms, folders_left_out";
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%SZ', 'now')";

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Command,
    Page,
    Search,
}

impl Kind {
    /// As it is stored.
    fn name(self) -> &'static str {
        match self {
            Kind::Command => "command",
            Kind::Page => "page",
            Kind::Search => "search",
        }
    }
}

impl FromSql for Kind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Kind> {
        let name = value.as_str()?;
        [Kind::Command, Kind::Page, Kind::Search]
            .into_iter()
            .find(|kind| kind.name() == name)
            .ok_or(FromSqlError::InvalidType)
    }
}

/// A step as the chat shows it, without its result.
#[derive(Clone, Debug, Serialize)]
pub struct Step {
    pub id: String,
    pub kind: Kind,
    /// The length of the reply before it, in UTF-16 units.
    pub place: i64,
    /// The first line of the input that is not only white space, or its beginning.
    /// It ends with `…` if there is more than that.
    pub title: String,
    /// `waiting`, `running`, `done`, `failed`, `refused` or `stopped`.
    pub state: String,
    pub exit_code: Option<i32>,
    /// Why it was refused or ended, for the operator.
    pub reason: Option<String>,
    pub created_at: String,
    /// When it began to run. `None` while it waits, and if it never ran.
    pub started_at: Option<String>,
    /// From `started_at` on. Also `None` if nobody saw its end, as after a crash of the app.
    pub duration_ms: Option<i64>,
    /// Why each folder of the agent that the command had to do without could not be
    /// used, as sentences for the operator. That is no failure.
    pub folders_left_out: Vec<String>,
}

impl Step {
    fn from_row(row: &Row) -> rusqlite::Result<Step> {
        let input: String = row.get("input")?;
        Ok(Step {
            id: row.get("id")?,
            kind: row.get("kind")?,
            place: row.get("place")?,
            title: title(&input),
            state: row.get("state")?,
            exit_code: row.get("exit_code")?,
            reason: row.get("reason")?,
            created_at: row.get("created_at")?,
            started_at: row.get("started_at")?,
            duration_ms: row.get("duration_ms")?,
            folders_left_out: row.get::<_, Sentences>("folders_left_out")?.0,
        })
    }
}

/// As they are stored, which is as JSON.
struct Sentences(Vec<String>);

impl FromSql for Sentences {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Sentences> {
        let sentences = serde_json::from_str(value.as_str()?);
        let sentences = sentences.map_err(|error| FromSqlError::Other(error.into()))?;
        Ok(Sentences(sentences))
    }
}

/// See [`Step::title`]. One line of a command must not look like all of it.
fn title(input: &str) -> String {
    let mut lines = input.lines();
    let line = lines.find(|line| !line.trim().is_empty()).unwrap_or("");
    let title: String = line.chars().take(MAX_TITLE_CHARS).collect();
    let visible = |text: &str| text.chars().filter(|c| !c.is_whitespace()).count();
    if visible(&title) == visible(input) {
        return title;
    }
    let mut title: String = line.chars().take(MAX_TITLE_CHARS - 1).collect();
    title.push('…');
    title
}

#[derive(Debug, Serialize)]
pub struct StepDetail {
    #[serde(flatten)]
    pub step: Step,
    pub input: String,
    pub output: String,
    /// How many characters are missing in the middle of the output, if so. It also has a
    /// line that says so in that place, but a program can print the same line.
    pub characters_left_out: Option<i64>,
    pub visits: Vec<Visit>,
    /// What the command did with the key of its agent.
    pub ssh: Vec<Use>,
}

/// How a step begins.
#[derive(Clone, Debug)]
pub enum Start {
    /// Until `running` is called for it.
    Waiting,
    Running,
    /// For this reason, which is for the operator. The step has ended with that.
    Refused(String),
}

/// How a step ended.
#[derive(Clone, Debug, Default)]
pub struct StepEnd {
    /// `done`, `failed`, `refused` or `stopped`.
    pub state: &'static str,
    pub exit_code: Option<i32>,
    pub reason: Option<String>,
    pub output: String,
    /// See [`StepDetail::characters_left_out`].
    pub characters_left_out: Option<i64>,
    pub visits: Vec<Visit>,
    pub ssh: Vec<Use>,
    pub duration_ms: Option<i64>,
}

/// Stores a step of a reply that is being written, and returns its id. `call_id` is
/// the id that Claude Code gave to the call.
///
/// If this fails, what the step stands for must not start. Once the reply was stopped
/// or has ended, it always fails.
pub async fn begin(
    app: &App,
    message_id: &str,
    call_id: Option<&str>,
    kind: Kind,
    input: &str,
    start: Start,
) -> anyhow::Result<String> {
    let id = Uuid::new_v4().simple().to_string();
    let (own, step_id) = (app.clone(), id.clone());
    let (message_id, call_id) = (message_id.to_owned(), call_id.map(str::to_owned));
    let input = input.to_owned();
    let (state, reason) = match start {
        Start::Waiting => ("waiting", None),
        Start::Running => ("running", None),
        Start::Refused(reason) => ("refused", Some(reason)),
    };
    app.db
        .call(move |c| {
            let place = {
                let replies = own.chats.running();
                let reply = going_on(&replies, &message_id)?;
                let call = call_id.as_ref().and_then(|id| reply.places.get(id));
                call.copied().unwrap_or(reply.utf16_units) as i64
            };
            let insert = format!(
                "INSERT INTO steps (id, message_id, call_id, kind, place, input, state, reason,
                                    created_at, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                         {NOW}, iif(?7 = 'running', {NOW}, NULL))"
            );
            let kind = kind.name();
            let values = params![
                step_id, message_id, call_id, kind, place, input, state, reason
            ];
            change(c, &own, &insert, values)?;
            Ok(())
        })
        .await?;
    Ok(id)
}

/// For a step that was waiting, with the sentences of [`Step::folders_left_out`]. If this
/// fails, what the step stands for must not start. Once the reply was stopped or has
/// ended, it always fails.
pub async fn running(app: &App, step_id: &str, folders_left_out: &[String]) -> anyhow::Result<()> {
    let (own, step_id) = (app.clone(), step_id.to_owned());
    let folders_left_out = serde_json::to_string(folders_left_out)?;
    app.db
        .call(move |c| {
            let message_id = reply_of(c, &step_id)?.context("the step was deleted")?;
            going_on(&own.chats.running(), &message_id)?;
            let update = format!(
                "UPDATE steps SET state = 'running', started_at = {NOW}, folders_left_out = ?2
                 WHERE id = ?1 AND state = 'waiting'"
            );
            let changed = change(c, &own, &update, [step_id, folders_left_out])?;
            ensure!(changed, "the step was not waiting any more");
            Ok(())
        })
        .await
}

/// Stores how a step ended. Does nothing if it had an end before, as it has once
/// its reply has ended.
pub async fn finish(app: &App, step_id: &str, end: StepEnd) -> anyhow::Result<()> {
    let (own, step_id) = (app.clone(), step_id.to_owned());
    let visits = serde_json::to_string(&end.visits)?;
    let ssh = serde_json::to_string(&end.ssh)?;
    app.db
        .call(move |c| {
            // If the end of the reply could not be stored, the step is still open here.
            let message_id = reply_of(c, &step_id)?;
            if !message_id.is_some_and(|id| is_being_written(&own, &id)) {
                return Ok(());
            }
            let update = "UPDATE steps SET state = ?2, exit_code = ?3, reason = ?4, output = ?5,
                                           visits = ?6, duration_ms = ?7,
                                           characters_left_out = ?8, ssh = ?9
                          WHERE id = ?1 AND state IN ('waiting', 'running')";
            let values = params![
                step_id,
                end.state,
                end.exit_code,
                end.reason,
                end.output,
                visits,
                end.duration_ms,
                end.characters_left_out,
                ssh
            ];
            change(c, &own, update, values)?;
            Ok(())
        })
        .await
}

/// The reply of a step. None if the step was deleted.
fn reply_of(c: &Connection, step_id: &str) -> rusqlite::Result<Option<String>> {
    let select = "SELECT message_id FROM steps WHERE id = ?1";
    c.query_row(select, [step_id], |row| row.get(0)).optional()
}

/// The reply, if something may still begin in it. Only inside `Db::call`: the end of
/// a reply is stored there, too, so no step begins after that.
fn going_on<'a>(
    replies: &'a HashMap<String, Running>,
    message_id: &str,
) -> anyhow::Result<&'a Running> {
    let mut replies = replies.values();
    let reply = replies.find(|reply| reply.message_id == message_id);
    let reply = reply.context("the reply has ended")?;
    ensure!(!reply.stop.is_cancelled(), "the reply was stopped");
    Ok(reply)
}

fn is_being_written(app: &App, message_id: &str) -> bool {
    let replies = app.chats.running();
    replies.values().any(|reply| reply.message_id == message_id)
}

pub async fn detail(app: &App, step_id: &str) -> anyhow::Result<Option<StepDetail>> {
    let (own, step_id) = (app.clone(), step_id.to_owned());
    app.db
        .call(move |c| {
            let select = format!(
                "SELECT {COLUMNS}, output, characters_left_out, visits, ssh, message_id,
                        (SELECT body FROM messages WHERE messages.id = message_id) AS reply
                 FROM steps WHERE id = ?1"
            );
            let found = c.query_row(&select, [step_id], |row| {
                let detail = StepDetail {
                    step: Step::from_row(row)?,
                    input: row.get("input")?,
                    output: row.get("output")?,
                    characters_left_out: row.get("characters_left_out")?,
                    visits: Vec::new(),
                    ssh: Vec::new(),
                };
                let others: [String; 4] = [
                    row.get("visits")?,
                    row.get("ssh")?,
                    row.get("message_id")?,
                    row.get("reply")?,
                ];
                Ok((detail, others))
            });
            let Some((mut detail, [visits, ssh, message_id, reply])) = found.optional()? else {
                return Ok(None);
            };
            detail.visits = serde_json::from_str(&visits)?;
            detail.ssh = serde_json::from_str(&ssh)?;
            // As in the list of messages.
            if !is_being_written(&own, &message_id) {
                show_unfinished(slice::from_mut(&mut detail.step), &reply);
            }
            Ok(Some(detail))
        })
        .await
}

/// Runs a statement that adds or changes one step, and tells the browsers. `false`
/// if it changed none.
fn change(
    c: &mut Connection,
    app: &App,
    statement: &str,
    values: impl Params,
) -> anyhow::Result<bool> {
    let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let returning = format!("{statement} RETURNING {COLUMNS}, message_id");
    let changed = transaction.query_row(&returning, values, |row| {
        Ok((row.get::<_, String>("message_id")?, Step::from_row(row)?))
    });
    let Some((message_id, step)) = changed.optional()? else {
        return Ok(false);
    };
    let conversation_id: String = transaction.query_row(
        "SELECT conversation_id FROM messages WHERE id = ?1",
        [&message_id],
        |row| row.get(0),
    )?;
    transaction.commit()?;
    announce(app, &conversation_id, &message_id, step);
    Ok(true)
}

/// Tells the browsers of a change that has been stored. Only inside `Db::call`, so
/// that whoever has read the step without the change gets the event later.
pub(crate) fn announce(app: &App, conversation_id: &str, message_id: &str, step: Step) {
    // As for the parts of the text, whose order with the steps then holds.
    let _texts = app.chats.running();
    app.events.send(Event::ChatStep {
        conversation_id: conversation_id.to_owned(),
        message_id: message_id.to_owned(),
        step,
    });
}

/// The steps of all messages in a conversation, by message, in their order.
pub(crate) fn of_conversation(
    c: &Connection,
    conversation_id: &str,
) -> anyhow::Result<HashMap<String, Vec<Step>>> {
    let mut steps: HashMap<String, Vec<Step>> = HashMap::new();
    let select = format!(
        "SELECT {COLUMNS}, message_id FROM steps
         WHERE message_id IN (SELECT id FROM messages WHERE conversation_id = ?1) ORDER BY rowid"
    );
    let mut select = c.prepare(&select)?;
    let mut rows = select.query([conversation_id])?;
    while let Some(row) = rows.next()? {
        let of_message = steps.entry(row.get("message_id")?).or_default();
        of_message.push(Step::from_row(row)?);
    }
    Ok(steps)
}

/// Before the messages of the conversation are deleted, in the same transaction.
pub(crate) fn delete_of_conversation(c: &Connection, conversation_id: &str) -> anyhow::Result<()> {
    c.execute(
        "DELETE FROM steps
         WHERE message_id IN (SELECT id FROM messages WHERE conversation_id = ?1)",
        [conversation_id],
    )?;
    Ok(())
}

/// The text of a reply as its places count it.
struct Units(Vec<u16>);

impl Units {
    fn of(text: &str) -> Units {
        Units(text.encode_utf16().collect())
    }

    /// This place, or the last one before it that is in this text and not inside a
    /// character of two units. The place may come from a text that was different.
    fn nearest(&self, place: i64) -> i64 {
        let place = place.min(self.0.len() as i64);
        let next = self.0.get(place as usize);
        let is_inside = next.is_some_and(|unit| (0xDC00..=0xDFFF).contains(unit));
        place - i64::from(is_inside)
    }
}

/// For the transaction that stores the end of a reply with this text. Steps that are
/// still open have stopped, and the places are those in this text. `places` has them
/// for the calls that are known. Returns the steps that have stopped.
pub(crate) fn end_with_reply(
    c: &Connection,
    message_id: &str,
    text: &str,
    places: &[(String, usize)],
    reason: Option<&str>,
) -> anyhow::Result<Vec<Step>> {
    let units = Units::of(text);
    let places: HashMap<&str, i64> = places
        .iter()
        .map(|(call, place)| (call.as_str(), *place as i64))
        .collect();
    let steps: Vec<(i64, Option<String>, i64)> = c
        .prepare("SELECT rowid, call_id, place FROM steps WHERE message_id = ?1")?
        .query_map([message_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    for (row, call, before) in steps {
        let known = call.and_then(|call| places.get(call.as_str()).copied());
        let place = units.nearest(known.unwrap_or(before));
        if place != before {
            let update = "UPDATE steps SET place = ?1 WHERE rowid = ?2";
            c.execute(update, [place, row])?;
        }
    }
    let stopped = c
        .prepare(&format!(
            "UPDATE steps SET state = 'stopped', reason = ?2
             WHERE message_id = ?1 AND state IN ('waiting', 'running') RETURNING {COLUMNS}"
        ))?
        .query_map(params![message_id, reason], Step::from_row)?
        .collect::<Result<_, _>>()?;
    Ok(stopped)
}

/// `end_with_reply` for the replies that nobody writes any more, although they are
/// stored as unfinished: those of one conversation, or all.
pub(crate) fn end_unfinished(
    c: &Connection,
    conversation_id: Option<&str>,
    reason: Option<&str>,
) -> anyhow::Result<()> {
    let replies: Vec<(String, String)> = c
        .prepare(
            "SELECT id, body FROM messages
             WHERE state = 'streaming' AND (?1 IS NULL OR conversation_id = ?1)",
        )?
        .query_map([conversation_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (id, text) in replies {
        end_with_reply(c, &id, &text, &[], reason)?;
    }
    Ok(())
}

/// Shows the steps of such a reply as `end_unfinished` will store them. Changes
/// nothing for a reply whose end was stored.
pub(crate) fn show_unfinished(steps: &mut [Step], text: &str) {
    let units = Units::of(text);
    for step in steps {
        step.place = units.nearest(step.place);
        if ["waiting", "running"].contains(&step.state.as_str()) {
            step.state = "stopped".to_owned();
        }
    }
}

/// What Claude Code says about the calls of one turn. The tools of the app store
/// their own steps, and only learn their places here. A search is known from here
/// alone.
pub(crate) struct Calls<'a> {
    app: &'a App,
    conversation_id: &'a str,
    message_id: &'a str,
    /// The searches without a result, by call: the step, and when it began.
    searches: HashMap<String, (String, Instant)>,
}

/// The input of a search.
#[derive(Deserialize)]
struct Query {
    query: String,
}

impl Calls<'_> {
    pub(crate) fn new<'a>(
        app: &'a App,
        conversation_id: &'a str,
        message_id: &'a str,
    ) -> Calls<'a> {
        Calls {
            app,
            conversation_id,
            message_id,
            searches: HashMap::new(),
        }
    }

    /// All text before the call has arrived.
    pub(crate) async fn called(&mut self, id: String, name: &str, input: String) {
        // Before the database is asked. A step that is stored later finds it here.
        let place = {
            let mut running = self.app.chats.running();
            let Some(reply) = running.get_mut(self.conversation_id) else {
                return;
            };
            let place = reply.utf16_units;
            reply.places.insert(id.clone(), place);
            place as i64
        };
        let stored = if name == SEARCH {
            self.search(id, input).await
        } else {
            self.correct(id, place).await
        };
        // Not the end of the reply. A search has begun already, and cannot be held.
        log_failure(stored);
    }

    async fn search(&mut self, call_id: String, input: String) -> anyhow::Result<()> {
        // If it is something else, Claude Code will refuse it.
        let query = serde_json::from_str(&input).map_or(input, |Query { query }| query);
        let begun = Instant::now();
        let (app, call, kind) = (self.app, Some(call_id.as_str()), Kind::Search);
        let step_id = begin(app, self.message_id, call, kind, &query, Start::Running).await?;
        self.searches.insert(call_id, (step_id, begun));
        Ok(())
    }

    /// Gives a step its place that was stored before Claude Code named its call.
    async fn correct(&self, call_id: String, place: i64) -> anyhow::Result<()> {
        let (own, message_id) = (self.app.clone(), self.message_id.to_owned());
        let correct = self.app.db.call(move |c| {
            let update = "UPDATE steps SET place = ?1
                          WHERE message_id = ?2 AND call_id = ?3 AND place <> ?1";
            change(c, &own, update, params![place, message_id, call_id])?;
            Ok(())
        });
        correct.await
    }

    pub(crate) async fn returned(&mut self, id: &str, failed: bool, output: String) {
        let Some((step_id, begun)) = self.searches.remove(id) else {
            return;
        };
        let end = StepEnd {
            state: if failed { "failed" } else { "done" },
            output,
            duration_ms: i64::try_from(begun.elapsed().as_millis()).ok(),
            ..StepEnd::default()
        };
        log_failure(finish(self.app, &step_id, end).await);
    }
}

fn log_failure(stored: anyhow::Result<()>) {
    if let Err(error) = stored {
        eprintln!("cannot store a step: {error:#}");
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::db::Db;

    /// Whoever reads a column goes through all that are before it. Otherwise a list of steps
    /// would read all of the outputs, which it does not have.
    #[tokio::test]
    async fn long_texts_that_no_list_needs_come_last_in_the_table() {
        let tmp = TempDir::new().unwrap();
        let db = Db::open(&tmp.path().join("manager.db")).unwrap();
        let table = db.call(|c| {
            let select = "SELECT name FROM pragma_table_info('steps') ORDER BY cid";
            let mut select = c.prepare(select)?;
            let names = select.query_map([], |row| row.get(0))?;
            Ok(names.collect::<Result<Vec<String>, _>>()?)
        });
        let table = table.await.unwrap();
        let place = |name: &str| {
            let place = table.iter().position(|column| column == name);
            place.unwrap_or_else(|| panic!("the table has no column {name}"))
        };

        let first_long = place("visits").min(place("output")).min(place("ssh"));
        // `of_conversation` reads `message_id` besides them.
        for name in COLUMNS.split(',').map(str::trim).chain(["message_id"]) {
            assert!(place(name) < first_long, "a list would read past {name}");
        }
    }
}
