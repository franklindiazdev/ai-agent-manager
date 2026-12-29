//! Conversations with the agents. Every message of the operator gets a reply,
//! which one turn of Claude Code writes in a task of its own, whether or not a
//! browser is there.
//!
//! The text of a running reply is in memory. The database gets it from time to
//! time, and complete at the end.

use std::collections::HashMap;
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::FutureExt;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::access::{self, Access, Internet};
use crate::agents::role_file::RoleFile;
use crate::agents::store;
use crate::api::App;
use crate::claude::runner::{
    SessionRef, TurnError, TurnEvent, TurnRequest, TurnResult, remove_session, run_turn,
};
use crate::db::{Db, empty_wal};
use crate::events::Event;
use crate::steps::{self, Calls, Step};
use crate::tools;

const MAX_MESSAGE_CHARS: usize = 20_000;
const MAX_RUNNING: usize = 4;
const PREVIEW_CHARS: usize = 100;
const MAX_TITLE_CHARS: usize = 100;
/// For one reply, with everything that belongs to it.
const TIME_LIMIT: Duration = Duration::from_secs(10 * 60);
/// The same for an agent with commands or internet.
const LONG_TIME_LIMIT: Duration = Duration::from_secs(30 * 60);
/// Between two writes of a text that is still growing.
const SAVE_EVERY: Duration = Duration::from_secs(1);
/// How often the end of a reply is written if that fails.
const SAVE_ATTEMPTS: usize = 3;

const LOST_CONTEXT: &str =
    "Earlier context for this conversation was lost. The agent still has its notes.";
const RESTARTED: &str = "The app was restarted during this reply.";
/// The same for a step.
const STEP_RESTARTED: &str = "The app was restarted.";
const NOT_SAVED: &str = "The reply could not be saved.";

#[derive(Debug, Serialize)]
pub struct Conversation {
    pub id: String,
    pub created_at: String,
    /// What the operator calls it, on one line.
    pub title: Option<String>,
    /// The beginning of the operator's first message, on one line.
    pub preview: String,
}

impl Conversation {
    /// For the rows of `conversations c` that `condition` chooses, in any order.
    fn select(condition: &str) -> String {
        format!(
            "SELECT c.id, c.created_at, c.title, m.body
             FROM conversations c
             LEFT JOIN (SELECT conversation_id, min(rowid) AS message
                        FROM messages WHERE author = 'operator'
                        GROUP BY conversation_id) first ON first.conversation_id = c.id
             LEFT JOIN messages m ON m.rowid = first.message
             WHERE {condition}"
        )
    }

    fn from_row(row: &Row) -> rusqlite::Result<Conversation> {
        let first: Option<String> = row.get(3)?;
        let first = one_line(&first.unwrap_or_default());
        Ok(Conversation {
            id: row.get(0)?,
            created_at: row.get(1)?,
            title: row.get(2)?,
            preview: first.chars().take(PREVIEW_CHARS).collect(),
        })
    }
}

/// The words, with one space in between.
fn one_line(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.join(" ")
}

#[derive(Debug, Serialize)]
pub struct Message {
    pub id: String,
    pub author: String,
    pub body: String,
    pub state: String,
    pub error: Option<String>,
    pub created_at: String,
    /// What the agent did for a reply, in the order in which it began.
    pub steps: Vec<Step>,
}

impl Message {
    fn from_row(row: &Row) -> rusqlite::Result<Message> {
        Ok(Message {
            id: row.get(0)?,
            author: row.get(1)?,
            body: row.get(2)?,
            state: row.get(3)?,
            error: row.get(4)?,
            created_at: row.get(5)?,
            steps: Vec::new(),
        })
    }
}

/// Why a request about conversations is refused. It travels inside
/// `anyhow::Error`.
#[derive(Debug)]
pub enum ChatError {
    NoAgent,
    NoConversation,
    Archived,
    Busy,
    TooManyReplies,
    TitleTooLong,
    Invalid(String),
}

impl ChatError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoAgent | Self::NoConversation => "not_found",
            Self::Archived => "archived",
            Self::Busy => "busy",
            Self::TooManyReplies => "too_many_replies",
            Self::TitleTooLong => "invalid_title",
            Self::Invalid(_) => "invalid_message",
        }
    }
}

impl fmt::Display for ChatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAgent => f.write_str("There is no such agent."),
            Self::NoConversation => f.write_str("There is no such conversation."),
            Self::Archived => f.write_str("Restore this agent before changing its conversations."),
            Self::Busy => f.write_str("Wait for the reply in this conversation, or stop it."),
            Self::TooManyReplies => write!(
                f,
                "{MAX_RUNNING} replies are being written. Wait until one is ready, or stop one."
            ),
            Self::TitleTooLong => write!(
                f,
                "The title is too long. Use {MAX_TITLE_CHARS} characters or fewer."
            ),
            Self::Invalid(problem) => f.write_str(problem),
        }
    }
}

impl std::error::Error for ChatError {}

/// The replies that are being written at this moment.
///
/// Inside `Db::call`, this and the database fit together: a reply is here
/// before it is stored as unfinished, and leaves together with the write of its
/// end. So this lock may be taken there, but nobody may wait for the database
/// while holding it.
#[derive(Clone)]
pub struct Chats {
    /// By conversation, because each has one at a time.
    running: Arc<Mutex<HashMap<String, Running>>>,
    time_limit: Duration,
    long_time_limit: Duration,
    save_every: Duration,
}

pub(crate) struct Running {
    agent_id: String,
    pub(crate) message_id: String,
    /// Cancelled by the operator, and in any case before the end is stored. No step
    /// begins after that.
    pub(crate) stop: CancellationToken,
    /// What has arrived so far.
    text: String,
    /// The length of `text` as JavaScript counts it.
    pub(crate) utf16_units: usize,
    /// The length of `text` before each call that Claude Code has named, by the id
    /// of the call.
    pub(crate) places: HashMap<String, usize>,
}

impl Default for Chats {
    fn default() -> Chats {
        Chats::with_times(TIME_LIMIT, LONG_TIME_LIMIT, SAVE_EVERY)
    }
}

impl Chats {
    /// With other times than usual: how long a reply may take, the same for an agent
    /// with commands or internet, and the time between two writes of its text to the
    /// database.
    pub fn with_times(
        time_limit: Duration,
        long_time_limit: Duration,
        save_every: Duration,
    ) -> Chats {
        Chats {
            running: Arc::default(),
            time_limit,
            long_time_limit,
            save_every,
        }
    }

    pub(crate) fn running(&self) -> MutexGuard<'_, HashMap<String, Running>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn time_limit(&self, access: &Access) -> Duration {
        if access.commands || access.internet != Internet::None {
            self.long_time_limit
        } else {
            self.time_limit
        }
    }

    /// Stops every running reply of an agent.
    pub(crate) fn stop_agent(&self, agent_id: &str) {
        for reply in self.running().values() {
            if reply.agent_id == agent_id {
                reply.stop.cancel();
            }
        }
    }

    /// Whether a reply of an agent has not ended yet.
    pub(crate) fn has_reply_of(&self, agent_id: &str) -> bool {
        let running = self.running();
        running.values().any(|reply| reply.agent_id == agent_id)
    }

    /// Frees the conversation of a reply. Another reply that is running there by
    /// now is left alone.
    fn remove(&self, conversation_id: &str, message_id: &str) {
        let mut running = self.running();
        if running
            .get(conversation_id)
            .is_some_and(|reply| reply.message_id == message_id)
        {
            running.remove(conversation_id);
        }
    }

    /// The text so far, if this reply is running.
    fn partial_text(&self, conversation_id: &str, message_id: &str) -> Option<String> {
        let running = self.running();
        let reply = running.get(conversation_id)?;
        (reply.message_id == message_id).then(|| reply.text.clone())
    }
}

/// The conversations of an agent, newest first.
pub async fn list(app: &App, agent_id: &str) -> anyhow::Result<Vec<Conversation>> {
    let agent_id = agent_id.to_owned();
    app.db
        .call(move |c| {
            agent_state(c, &agent_id)?;
            let select = Conversation::select("c.agent_id = ?1");
            let conversations = c
                .prepare(&format!(
                    "{select} ORDER BY c.created_at DESC, c.rowid DESC"
                ))?
                .query_map([&agent_id], Conversation::from_row)?
                .collect::<Result<_, _>>()?;
            Ok(conversations)
        })
        .await
}

pub async fn create(app: &App, agent_id: &str) -> anyhow::Result<Conversation> {
    let agent_id = agent_id.to_owned();
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if agent_state(&transaction, &agent_id)? == "archived" {
                return Err(ChatError::Archived.into());
            }
            let conversation = transaction.query_row(
                "INSERT INTO conversations (id, agent_id, created_at)
                 VALUES (lower(hex(randomblob(16))), ?1, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
                 RETURNING id, created_at",
                [&agent_id],
                |row| {
                    Ok(Conversation {
                        id: row.get(0)?,
                        created_at: row.get(1)?,
                        title: None,
                        preview: String::new(),
                    })
                },
            )?;
            transaction.commit()?;
            Ok(conversation)
        })
        .await
}

/// Gives a conversation another title, or none if there are no words in it. The
/// agent does not get it.
pub async fn rename(
    app: &App,
    conversation_id: &str,
    title: Option<&str>,
) -> anyhow::Result<Conversation> {
    let title = one_line(title.unwrap_or_default());
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(ChatError::TitleTooLong.into());
    }
    let (own, id) = (app.clone(), conversation_id.to_owned());
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let agent_id = find_open(&transaction, &id)?.agent_id;
            transaction.execute(
                "UPDATE conversations SET title = nullif(?1, '') WHERE id = ?2",
                [&title, &id],
            )?;
            let select = Conversation::select("c.id = ?1");
            let conversation = transaction.query_row(&select, [&id], Conversation::from_row)?;
            transaction.commit()?;
            announce(&own, agent_id);
            Ok(conversation)
        })
        .await
}

/// Deletes a conversation, with its messages and what Claude Code keeps of it. Its
/// text is then not in the files of the database either. The notes stay, also those
/// that the agent wrote in it.
pub async fn delete(app: &App, conversation_id: &str) -> anyhow::Result<()> {
    let (own, id) = (app.clone(), conversation_id.to_owned());
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let found = find_open(&transaction, &id)?;
            // From here to the end no turn can begin, because its message has to be
            // stored first, and nobody else has the database.
            if own.chats.running().contains_key(&id) {
                return Err(ChatError::Busy.into());
            }
            // First, so that the operator can try again if it fails.
            if let Some(session) = &found.claude_session_id {
                remove_session(&own, &found.agent_id, session.parse()?)?;
            }
            steps::delete_of_conversation(&transaction, &id)?;
            tools::forget_requests(&transaction, &found.agent_id, &id)?;
            transaction.execute("DELETE FROM messages WHERE conversation_id = ?1", [&id])?;
            transaction.execute("DELETE FROM conversations WHERE id = ?1", [&id])?;
            transaction.commit()?;
            announce(&own, found.agent_id);
            empty_wal(c, "a conversation");
            Ok(())
        })
        .await
}

/// On the thread that makes the change, because the request may have been dropped by
/// the time that it is made.
fn announce(app: &App, agent_id: String) {
    app.events.send(Event::ConversationChanged { agent_id });
}

/// The messages of a conversation, oldest first. An unfinished reply has all
/// the text whose `chat.delta` has been sent, and nothing more.
pub async fn messages(app: &App, conversation_id: &str) -> anyhow::Result<Vec<Message>> {
    let (chats, conversation_id) = (app.chats.clone(), conversation_id.to_owned());
    app.db
        .call(move |c| {
            find(c, &conversation_id)?;
            let mut messages = c
                .prepare(
                    "SELECT id, author, body, state, error, created_at FROM messages
                     WHERE conversation_id = ?1 ORDER BY rowid",
                )?
                .query_map([&conversation_id], Message::from_row)?
                .collect::<Result<Vec<_>, _>>()?;
            let mut steps = steps::of_conversation(c, &conversation_id)?;
            for message in &mut messages {
                message.steps = steps.remove(&message.id).unwrap_or_default();
                if message.state != "streaming" {
                    continue;
                }
                match chats.partial_text(&conversation_id, &message.id) {
                    Some(text) => message.body = text,
                    // Nobody writes it any more, so storing its end has failed.
                    None => {
                        message.state = "failed".to_owned();
                        message.error = Some(NOT_SAVED.to_owned());
                        steps::show_unfinished(&mut message.steps, &message.body);
                    }
                }
            }
            Ok(messages)
        })
        .await
}

/// Stores a message of the operator and starts the reply. Returns the id of
/// the reply. A message that is refused leaves nothing behind.
pub async fn send(app: &App, conversation_id: &str, text: String) -> anyhow::Result<String> {
    check_text(&text)?;
    let id = conversation_id.to_owned();
    let conversation = app.db.call(move |c| find_open(c, &id)).await?;
    let role = store::role_for_turn(app, &conversation.agent_id).await?;
    let access = access::get(app, &conversation.agent_id).await?;
    let reply = Reply::begin(app, conversation_id, conversation.agent_id)?;
    let message_id = reply.message_id.clone();
    // The request may be given up at any moment, but a message that has been
    // stored gets its reply.
    let started = tokio::spawn(async move {
        let session = reply.store(text.clone()).await?;
        let turn = Turn {
            reply,
            role,
            access,
            message: text,
            session,
        };
        tokio::spawn(turn.run());
        anyhow::Ok(())
    });
    started.await??;
    Ok(message_id)
}

fn check_text(text: &str) -> Result<(), ChatError> {
    let problem = if text.trim().is_empty() {
        "Write a message."
    } else if text.chars().count() > MAX_MESSAGE_CHARS {
        "The message is too long. Use 20,000 characters or fewer."
    } else {
        return Ok(());
    };
    Err(ChatError::Invalid(problem.to_owned()))
}

/// Stops the reply that is running in a conversation, if there is one. It ends
/// soon after.
pub async fn stop(app: &App, conversation_id: &str) -> anyhow::Result<()> {
    let id = conversation_id.to_owned();
    app.db.call(move |c| find(c, &id)).await?;
    if let Some(reply) = app.chats.running().get(conversation_id) {
        reply.stop.cancel();
    }
    Ok(())
}

/// Ends the replies that were being written when the program stopped. Only for
/// the start of the program, and only once no other copy can be running.
pub async fn end_interrupted(db: &Db) -> anyhow::Result<()> {
    db.call(|c| {
        let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        steps::end_unfinished(&transaction, None, Some(STEP_RESTARTED))?;
        transaction.execute(
            "UPDATE messages SET state = 'failed', error = ?1 WHERE state = 'streaming'",
            [RESTARTED],
        )?;
        transaction.commit()?;
        Ok(())
    })
    .await
}

/// What a turn needs to know about its conversation.
struct Found {
    agent_id: String,
    agent_state: String,
    claude_session_id: Option<String>,
}

fn find(c: &Connection, conversation_id: &str) -> anyhow::Result<Found> {
    c.query_row(
        "SELECT a.id, a.state, c.claude_session_id
         FROM conversations c JOIN agents a ON a.id = c.agent_id WHERE c.id = ?1",
        [conversation_id],
        |row| {
            Ok(Found {
                agent_id: row.get(0)?,
                agent_state: row.get(1)?,
                claude_session_id: row.get(2)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| ChatError::NoConversation.into())
}

/// `find`, for a conversation that is to go on.
fn find_open(c: &Connection, conversation_id: &str) -> anyhow::Result<Found> {
    let found = find(c, conversation_id)?;
    if found.agent_state == "archived" {
        return Err(ChatError::Archived.into());
    }
    Ok(found)
}

fn agent_state(c: &Connection, agent_id: &str) -> anyhow::Result<String> {
    c.query_row(
        "SELECT state FROM agents WHERE id = ?1",
        [agent_id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| ChatError::NoAgent.into())
}

/// A reply that is being written. Dropping it, for whatever reason, frees its
/// conversation.
struct Reply {
    app: App,
    agent_id: String,
    conversation_id: String,
    message_id: String,
    stop: CancellationToken,
}

impl Drop for Reply {
    fn drop(&mut self) {
        let chats = &self.app.chats;
        chats.remove(&self.conversation_id, &self.message_id);
    }
}

/// What the database gets when a reply ends.
#[derive(Clone)]
struct End {
    body: String,
    /// See [`TurnResult::places`].
    places: Vec<(String, usize)>,
    state: &'static str,
    error: Option<String>,
    cost_usd: Option<f64>,
    duration_ms: Option<i64>,
}

impl Reply {
    /// Takes the place of the one reply that the conversation may have.
    fn begin(app: &App, conversation_id: &str, agent_id: String) -> Result<Reply, ChatError> {
        let mut running = app.chats.running();
        if running.contains_key(conversation_id) {
            return Err(ChatError::Busy);
        }
        if running.len() >= MAX_RUNNING {
            return Err(ChatError::TooManyReplies);
        }
        let reply = Reply {
            app: app.clone(),
            agent_id: agent_id.clone(),
            conversation_id: conversation_id.to_owned(),
            message_id: Uuid::new_v4().simple().to_string(),
            stop: CancellationToken::new(),
        };
        running.insert(
            conversation_id.to_owned(),
            Running {
                agent_id,
                message_id: reply.message_id.clone(),
                stop: reply.stop.clone(),
                text: String::new(),
                utf16_units: 0,
                places: HashMap::new(),
            },
        );
        Ok(reply)
    }

    /// Stores the message of the operator and the empty reply. Returns the
    /// session for the turn.
    async fn store(&self, text: String) -> anyhow::Result<SessionRef> {
        let conversation_id = self.conversation_id.clone();
        let message_id = self.message_id.clone();
        self.app
            .db
            .call(move |c| {
                let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
                // Looked at again. If the agent is archived after this, that
                // finds the reply and stops it.
                let found = find_open(&transaction, &conversation_id)?;
                // The database still has it as unfinished, although only one
                // reply can be running, and that is this one.
                steps::end_unfinished(&transaction, Some(&conversation_id), None)?;
                transaction.execute(
                    "UPDATE messages SET state = 'failed', error = ?1
                     WHERE conversation_id = ?2 AND state = 'streaming'",
                    [NOT_SAVED, &conversation_id],
                )?;
                let insert = "INSERT INTO messages
                                  (id, conversation_id, author, body, state, created_at)
                              VALUES (?1, ?2, ?3, ?4, ?5, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))";
                let operators = Uuid::new_v4().simple().to_string();
                let (id, reply_id) = (&conversation_id, &message_id);
                transaction.execute(insert, [&operators, id, "operator", &text, "done"])?;
                transaction.execute(insert, [reply_id, id, "agent", "", "streaming"])?;
                let session = match found.claude_session_id {
                    Some(session) => SessionRef::Resume(session.parse()?),
                    None => SessionRef::New(new_session(&transaction, &conversation_id)?),
                };
                transaction.commit()?;
                Ok(session)
            })
            .await
    }

    /// Adds a part to the text and sends it to the browsers.
    fn add(&self, part: String) {
        let mut running = self.app.chats.running();
        let Some(reply) = running.get_mut(&self.conversation_id) else {
            return;
        };
        let offset = reply.utf16_units;
        reply.utf16_units += part.encode_utf16().count();
        reply.text.push_str(&part);
        // Still under the lock: whoever has read the text without this part
        // gets the event later, and nobody gets it earlier.
        self.app.events.send(Event::ChatDelta {
            conversation_id: self.conversation_id.clone(),
            message_id: self.message_id.clone(),
            offset,
            text: part,
        });
    }

    fn text(&self) -> String {
        let chats = &self.app.chats;
        chats
            .partial_text(&self.conversation_id, &self.message_id)
            .unwrap_or_default()
    }

    async fn save_text(&self) -> anyhow::Result<()> {
        let (text, message_id) = (self.text(), self.message_id.clone());
        let save = self.app.db.call(move |c| {
            let update = "UPDATE messages SET body = ?1 WHERE id = ?2";
            c.execute(update, [text, message_id])?;
            Ok(())
        });
        save.await
    }

    /// Gives the conversation a new session, because Claude Code does not find the
    /// old one. The operator is told if the agent had answered in it.
    async fn replace_session(&self, old: Uuid) -> anyhow::Result<Uuid> {
        let app = self.app.clone();
        let agent_id = self.agent_id.clone();
        let conversation_id = self.conversation_id.clone();
        let message_id = self.message_id.clone();
        self.app
            .db
            .call(move |c| {
                let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
                // It can still have a damaged file with text. After this, nothing
                // says any more that it belongs to this conversation.
                remove_session(&app, &agent_id, old)?;
                let session = new_session(&transaction, &conversation_id)?;
                let answered: bool = transaction.query_row(
                    "SELECT EXISTS (SELECT 1 FROM messages WHERE conversation_id = ?1
                                    AND author = 'agent' AND state = 'done')",
                    [&conversation_id],
                    |row| row.get(0),
                )?;
                if answered {
                    transaction.execute(
                        "INSERT INTO messages
                             (id, conversation_id, author, body, state, created_at)
                         SELECT lower(hex(randomblob(16))), conversation_id, 'system', ?1, 'done',
                                created_at
                         FROM messages WHERE id = ?2",
                        [LOST_CONTEXT, &message_id],
                    )?;
                    // The messages are in the order of their row ids, and the
                    // reply comes after the notice.
                    transaction.execute(
                        "UPDATE messages SET rowid = (SELECT max(rowid) + 1 FROM messages)
                         WHERE id = ?1",
                        [&message_id],
                    )?;
                }
                transaction.commit()?;
                Ok(session)
            })
            .await
    }

    /// Stores the end, frees the conversation, and tells the browsers, which can
    /// then fetch the end and go on at once.
    async fn end(self, outcome: Result<TurnResult, TurnError>) {
        // From here on no step begins, however long it takes to store the end.
        self.stop.cancel();
        let failed = |state, error| End {
            body: self.text(),
            places: Vec::new(),
            state,
            error,
            cost_usd: None,
            duration_ms: None,
        };
        let end = match outcome {
            Ok(result) => End {
                body: result.text,
                places: result.places,
                state: "done",
                error: None,
                cost_usd: Some(result.cost_usd),
                duration_ms: i64::try_from(result.duration_ms).ok(),
            },
            Err(TurnError::Stopped) => failed("stopped", None),
            Err(error) => failed("failed", Some(error.to_string())),
        };
        for attempt in 1..=SAVE_ATTEMPTS {
            let Err(error) = self.save_end(end.clone()).await else {
                break;
            };
            eprintln!("cannot store the end of a reply: {error:#}");
            if attempt < SAVE_ATTEMPTS {
                sleep(self.app.chats.save_every).await;
            }
        }
        let events = self.app.events.clone();
        let ended = Event::ChatEnded {
            conversation_id: self.conversation_id.clone(),
            message_id: self.message_id.clone(),
        };
        drop(self);
        events.send(ended);
    }

    async fn save_end(&self, end: End) -> anyhow::Result<()> {
        let app = self.app.clone();
        let conversation_id = self.conversation_id.clone();
        let message_id = self.message_id.clone();
        let save = self.app.db.call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let stopped =
                steps::end_with_reply(&transaction, &message_id, &end.body, &end.places, None)?;
            transaction.execute(
                "UPDATE messages
                 SET body = ?1, state = ?2, error = ?3, cost_usd = ?4, duration_ms = ?5
                 WHERE id = ?6",
                params![
                    end.body,
                    end.state,
                    end.error,
                    end.cost_usd,
                    end.duration_ms,
                    message_id
                ],
            )?;
            transaction.commit()?;
            for step in stopped {
                steps::announce(&app, &conversation_id, &message_id, step);
            }
            // Here, so that whoever sees the end can send the next message.
            app.chats.remove(&conversation_id, &message_id);
            Ok(())
        });
        save.await
    }
}

/// Stores a new session id for the conversation.
fn new_session(c: &Connection, conversation_id: &str) -> anyhow::Result<Uuid> {
    let session = Uuid::new_v4();
    c.execute(
        "UPDATE conversations SET claude_session_id = ?1 WHERE id = ?2",
        [&session.to_string(), conversation_id],
    )?;
    Ok(session)
}

/// What it takes to write a reply.
struct Turn {
    reply: Reply,
    role: RoleFile,
    access: Access,
    message: String,
    session: SessionRef,
}

impl Turn {
    async fn run(self) {
        // Whatever happens, the reply gets an end.
        let outcome = AssertUnwindSafe(self.outcome()).catch_unwind().await;
        let outcome = outcome.unwrap_or_else(|_| Err(broken()));
        self.reply.end(outcome).await;
    }

    async fn outcome(&self) -> Result<TurnResult, TurnError> {
        // For both attempts together.
        let limit = self.reply.app.chats.time_limit(&self.access);
        let outcome = self.attempts(Instant::now() + limit).await;
        outcome.map_err(|error| match error {
            // An attempt only knows how much was left for it.
            TurnError::TimedOut(_) => TurnError::TimedOut(limit),
            error => error,
        })
    }

    async fn attempts(&self, deadline: Instant) -> Result<TurnResult, TurnError> {
        let outcome = self.attempt(self.session, deadline).await;
        let SessionRef::Resume(old) = self.session else {
            return outcome;
        };
        if outcome != Err(TurnError::SessionMissing) {
            return outcome;
        }
        let session = self.reply.replace_session(old).await;
        let session = session.map_err(|error| TurnError::Crashed(format!("{error:#}")))?;
        self.attempt(SessionRef::New(session), deadline).await
    }

    async fn attempt(
        &self,
        session: SessionRef,
        deadline: Instant,
    ) -> Result<TurnResult, TurnError> {
        let request = TurnRequest {
            agent_id: self.reply.agent_id.clone(),
            role: self.role.clone(),
            access: self.access.clone(),
            message_id: self.reply.message_id.clone(),
            message: self.message.clone(),
            session,
            time_limit: deadline.saturating_duration_since(Instant::now()),
        };
        let stop = self.reply.stop.clone();
        self.follow(run_turn(&self.reply.app, request, stop)).await
    }

    /// Passes the text and the steps on, and saves the text now and then, until the
    /// turn ends.
    async fn follow(&self, mut events: mpsc::Receiver<TurnEvent>) -> Result<TurnResult, TurnError> {
        let reply = &self.reply;
        let mut calls = Calls::new(&reply.app, &reply.conversation_id, &reply.message_id);
        let save_every = reply.app.chats.save_every;
        let mut next_save = Instant::now() + save_every;
        let mut unsaved = false;
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(TurnEvent::Text(part)) => {
                        reply.add(part);
                        unsaved = true;
                    }
                    Some(TurnEvent::Call { id, name, input }) => {
                        calls.called(id, &name, input).await;
                    }
                    Some(TurnEvent::Returned { id, failed, text }) => {
                        calls.returned(&id, failed, text).await;
                    }
                    Some(TurnEvent::Ended(outcome)) => return outcome,
                    None => return Err(broken()),
                },
                () = sleep_until(next_save), if unsaved => {
                    // Not the end of the reply: the text is still in memory.
                    if let Err(error) = reply.save_text().await {
                        eprintln!("cannot save the text of a reply: {error:#}");
                    }
                    unsaved = false;
                    next_save = Instant::now() + save_every;
                }
            }
        }
    }
}

/// A part of this program failed. The log has the details.
fn broken() -> TurnError {
    TurnError::Crashed("an error in AI Agent Manager, see the server log".to_owned())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::pin::pin;

    use futures_util::poll;
    use tempfile::TempDir;
    use tokio::sync::oneshot;

    use super::*;
    use crate::agents::delete;
    use crate::agents::store::AgentError;
    use crate::config::Config;
    use crate::events::Events;
    use crate::steps::{Kind, Start, StepEnd};
    use crate::tools::Queues;

    /// A reply that has just begun, in the only conversation of an app.
    async fn begin(tmp: &TempDir) -> Reply {
        let db = Db::open(&tmp.path().join("manager.db")).unwrap();
        let rows = "INSERT INTO agents VALUES ('a', 'helper', '', '', 'active', '');
                    INSERT INTO conversations (id, agent_id, created_at) VALUES ('c', 'a', '');";
        let stored = db.call(move |c| Ok(c.execute_batch(rows)?)).await;
        stored.unwrap();
        let app = App {
            config: Arc::new(Config {
                data_dir: tmp.path().to_owned(),
                home_dir: tmp.path().join("home"),
                home_link: None,
                path_dirs: Vec::new(),
                agents_dir: tmp.path().join("agents"),
                runtime_dir: tmp.path().join("run"),
                port: 0,
                allowed_hosts: Vec::new(),
                claude_bin: PathBuf::new(),
                self_bin: PathBuf::new(),
                tpm: PathBuf::new(),
                obscura_bin: None,
                stealth: false,
            }),
            db,
            events: Events::default(),
            chats: Chats::default(),
            queues: Queues::default(),
            no_commands: Default::default(),
        };
        let reply = Reply::begin(&app, "c", "a".to_owned()).unwrap();
        reply.store("Hello".to_owned()).await.unwrap();
        reply
    }

    fn end() -> End {
        End {
            body: "Hi".to_owned(),
            places: Vec::new(),
            state: "done",
            error: None,
            cost_usd: None,
            duration_ms: None,
        }
    }

    #[tokio::test]
    async fn the_conversation_is_free_once_the_end_is_stored() {
        let tmp = TempDir::new().unwrap();
        let old = begin(&tmp).await;
        let begin_again = || Reply::begin(&old.app, "c", "a".to_owned());
        assert!(matches!(begin_again(), Err(ChatError::Busy)));

        old.save_end(end()).await.unwrap();

        // Not only when the old reply is dropped, which comes a bit later and
        // leaves the new one alone.
        let app = old.app.clone();
        let _new = begin_again().unwrap();
        drop(old);
        let again = Reply::begin(&app, "c", "a".to_owned());
        assert!(matches!(again, Err(ChatError::Busy)));
    }

    #[tokio::test]
    async fn an_agent_is_not_deleted_before_its_reply_has_ended() {
        let tmp = TempDir::new().unwrap();
        let reply = begin(&tmp).await;
        let app = reply.app.clone();
        store::set_archived(&app, "a", true).await.unwrap();

        let refused = delete::delete(&app, "a", false).await;

        assert!(matches!(refused, Err(AgentError::Busy)), "{refused:?}");
        reply.save_end(end()).await.unwrap();
        delete::delete(&app, "a", false).await.unwrap();
    }

    #[tokio::test]
    async fn no_step_begins_once_the_reply_is_ending() {
        let tmp = TempDir::new().unwrap();
        // Stopped by the operator, and nobody has stored the end yet.
        let reply = begin(&tmp).await;
        let app = reply.app.clone();
        let step = |state| {
            let (app, message_id) = (&app, &reply.message_id);
            steps::begin(app, message_id, None, Kind::Command, "ls", state)
        };
        let waiting = step(Start::Waiting).await.unwrap();
        stop(&app, "c").await.unwrap();
        assert!(steps::running(&app, &waiting, &[]).await.is_err());
        assert!(step(Start::Running).await.is_err());
        // What has ended by then still gets its result.
        let end = StepEnd {
            state: "stopped",
            output: "half".to_owned(),
            ..StepEnd::default()
        };
        steps::finish(&app, &waiting, end).await.unwrap();
        let detail = steps::detail(&app, &waiting).await.unwrap().unwrap();
        assert_eq!((&*detail.step.state, &*detail.output), ("stopped", "half"));
    }

    #[tokio::test]
    async fn no_step_begins_while_the_end_cannot_be_stored() {
        let tmp = TempDir::new().unwrap();
        let reply = begin(&tmp).await;
        let app = reply.app.clone();
        let message_id = reply.message_id.clone();
        let step = |state| steps::begin(&app, &message_id, None, Kind::Command, "ls", state);
        let waiting = step(Start::Waiting).await.unwrap();
        let full = "CREATE TRIGGER full BEFORE UPDATE OF state ON messages
                    BEGIN SELECT RAISE(ABORT, 'the disk is full'); END";
        let full = app.db.call(move |c| Ok(c.execute_batch(full)?));
        full.await.unwrap();

        // Nobody has pressed Stop, and it is tried again after a second.
        let outcome = Err(TurnError::TimedOut(TIME_LIMIT));
        let mut end = pin!(reply.end(outcome));
        assert!(poll!(&mut end).is_pending());

        assert!(steps::running(&app, &waiting, &[]).await.is_err());
        assert!(step(Start::Running).await.is_err());
    }

    #[tokio::test]
    async fn a_message_that_waits_for_a_deletion_is_not_stored() {
        let tmp = TempDir::new().unwrap();
        let first = begin(&tmp).await;
        let app = first.app.clone();
        drop(first);

        // The deletion waits for the database. A turn is about to begin meanwhile, but
        // its message is not stored yet.
        let (holds, is_held) = oneshot::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let holder = app.db.clone();
        let holder = tokio::spawn(async move {
            let hold = move |_: &mut Connection| {
                let _ = holds.send(());
                Ok(released.recv()?)
            };
            holder.call(hold).await.unwrap();
        });
        is_held.await.unwrap();
        let mut deletion = pin!(delete(&app, "c"));
        assert!(poll!(&mut deletion).is_pending());
        let begun = Reply::begin(&app, "c", "a".to_owned()).unwrap();
        release.send(()).unwrap();
        holder.await.unwrap();
        let answer = deletion.await.unwrap_err();
        assert!(matches!(answer.downcast_ref(), Some(ChatError::Busy)));
        drop(begun);
        delete(&app, "c").await.unwrap();

        // This one had found the conversation before.
        let late = Reply::begin(&app, "c", "a".to_owned()).unwrap();
        let answer = late.store("Hello".to_owned()).await.unwrap_err();
        let missing = answer.downcast_ref();
        assert!(matches!(missing, Some(ChatError::NoConversation)));
        let count = "SELECT count(*) FROM messages";
        let count = app
            .db
            .call(move |c| Ok(c.query_row(count, [], |row| row.get::<_, i64>(0))?));
        assert_eq!(count.await.unwrap(), 0);
    }

    #[tokio::test]
    async fn a_turn_that_breaks_off_without_an_end_has_failed() {
        let tmp = TempDir::new().unwrap();
        let reply = begin(&tmp).await;
        let app = reply.app.clone();
        let role = RoleFile::new("helper", "Helps", None, "You help.\n");
        let access = access::get(&app, "a").await.unwrap();
        let turn = Turn {
            reply,
            role: role.unwrap(),
            access,
            message: "Hello".to_owned(),
            session: SessionRef::New(Uuid::new_v4()),
        };
        let (events, receiver) = mpsc::channel(1);
        events
            .send(TurnEvent::Text("Let".to_owned()))
            .await
            .unwrap();
        // As when the task of the turn panics.
        drop(events);

        let outcome = turn.follow(receiver).await;
        turn.reply.end(outcome).await;

        let reply = messages(&app, "c").await.unwrap().pop().unwrap();
        assert_eq!((&*reply.state, &*reply.body), ("failed", "Let"));
        assert!(reply.error.unwrap().contains("server log"));
    }
}
