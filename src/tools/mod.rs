//! The tools offered to an agent, on one Unix socket per session.
//!
//! The socket says which agent is calling. Nothing that arrives on it is
//! trusted: the agent may have been fooled by text that it read.

use std::convert::Infallible;
use std::fmt;
use std::future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::agents::role_file::content_hash;
use crate::api::App;
use crate::commands::{self, Browsers};
use crate::config::Config;
use crate::documents;
use crate::files::FileError;
use crate::notes::NoteError;
use crate::run_folder::RunFolder;
use crate::sandbox::{Gate, Reach, Secret};
use crate::section::Section;

mod answer;
mod files;
mod notes;
mod path;
mod state;
mod work;

pub use work::Queues;

pub(crate) const SOCKET: &str = "tools.sock";
/// More than the longest text of a file takes, also if each of its bytes is written with
/// an escape. A longer message is answered with an error.
const MAX_MESSAGE_BYTES: usize = 7 * 1024 * 1024;
const MAX_REQUEST_ID_CHARS: usize = 100;
/// What one channel serves at the same time. More have to wait.
const MAX_CONNECTIONS: usize = 4;
const MAX_CALLS: u32 = 8;
/// How many calls may wait for that. Each one is held in memory.
const MAX_WAITING: u32 = 32;
/// How many of the calls may read a page. The others that want to wait for these.
const MAX_PAGES: usize = 4;
/// How long the end of a channel waits, for its calls and for the removal of its folder
/// at the same time. A command needs far less for its end, unless the system holds one
/// of its processes.
const END_TIME: Duration = Duration::from_secs(3);
/// Where Claude Code puts the id that a call has in its output.
const CALL_ID: &str = "claudecode/toolUseId";

/// Who is on the other side of a channel.
pub struct SessionContext {
    pub agent_id: String,
    /// The reply that the agent is writing. Without one, it cannot run commands or read
    /// pages.
    pub message_id: Option<String>,
    /// What this reply is written with, to be hidden in all that commands print and pages
    /// say. The operator may have replaced it since. Without it, none of them starts.
    pub secret: Option<Secret>,
    /// Ends the calls like the end of the channel, and may come before it.
    pub stop: CancellationToken,
}

/// An open channel. `dir` holds `tools.sock`. Dropping it closes the
/// connections, ends the commands and removes the folder. Once the drop has
/// returned, no call on the channel changes or reads anything, unless its database
/// transaction had already begun, and no command starts. A command that was running
/// and the folder may go a moment later.
pub struct Channel {
    pub dir: PathBuf,
    folder: RunFolder,
    closed: CancellationToken,
    calls: Arc<Semaphore>,
    server: Option<JoinHandle<()>>,
}

impl Channel {
    /// Like a drop, but also waits until every call has ended and the folder is gone.
    /// So what the commands leave is stored before the reply ends.
    pub async fn close(mut self) {
        self.stop();
        // Those that wait for their turn give up, so this gets all places.
        let calls = timeout(END_TIME, self.calls.acquire_many(MAX_CALLS));
        // The removal has a limit of its own, which is shorter.
        let (ended, ()) = tokio::join!(calls, self.folder.remove());
        if ended.is_err() {
            eprintln!("a call of an agent goes on after the end of its session");
        }
    }

    fn stop(&self) {
        // First, because stopping the server only happens some time later, and
        // calls go on being handled until then. They also have tasks of their own,
        // which do not end with it.
        self.closed.cancel();
        // Stopping the server drops its connections, each of which then closes.
        if let Some(server) = &self.server {
            server.abort();
        }
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.stop();
    }
}

/// What the tools use of the world around the app. Only tests change something in it.
pub struct Outside {
    /// Makes the gate of a command or a page, from what the agent may reach and the names
    /// under which the app can be reached.
    pub new_gate: Box<dyn Fn(Reach, Vec<String>) -> Gate + Send + Sync>,
    /// Whether this computer has a browser for pages. Asked for each page.
    pub has_browser: fn(&Config) -> bool,
    /// How long a page may take in all.
    pub page_time: Duration,
    /// What the conversion of a document may use.
    pub documents: documents::Limits,
    /// How many bytes stay free on the disk of the app when an agent saves a file.
    pub free_space: u64,
    /// How long a file of a command waits for the one that the agent saves before it.
    pub turn_time: Duration,
}

impl Default for Outside {
    fn default() -> Outside {
        Outside {
            new_gate: Box::new(Gate::new),
            has_browser: |config| Browsers::find(config).is_any(),
            page_time: work::PAGE_TIME_LIMIT,
            documents: documents::Limits::default(),
            free_space: commands::Limits::default().free_space,
            turn_time: Duration::from_secs(60),
        }
    }
}

/// Creates a private folder with a socket, and serves the tools on it.
pub async fn open_channel(app: &App, ctx: SessionContext) -> anyhow::Result<Channel> {
    open_channel_with(app, ctx, Outside::default()).await
}

/// **Only for tests**, whose sites are on this computer: see [`Gate::with_lookup`]. The
/// program itself uses [`open_channel`].
pub async fn open_channel_with(
    app: &App,
    ctx: SessionContext,
    outside: Outside,
) -> anyhow::Result<Channel> {
    // From here on, a failure removes the folder.
    let folder = RunFolder::create(&app.config, Path::new(SOCKET))?;
    let dir = folder.path().to_owned();
    let socket = dir.join(SOCKET);

    let closed = ctx.stop.child_token();
    let calls = Arc::new(Semaphore::new(MAX_CALLS as usize));
    let mut channel = Channel {
        dir,
        folder,
        closed: closed.clone(),
        calls: calls.clone(),
        server: None,
    };
    let listener = UnixListener::bind(&socket)
        .with_context(|| format!("cannot listen on {}", socket.display()))?;
    let tools = Tools {
        app: app.clone(),
        agent_id: ctx.agent_id,
        message_id: ctx.message_id,
        secret: ctx.secret,
        outside: Arc::new(outside),
        closed,
        calls,
        room: Arc::new(Semaphore::new((MAX_CALLS + MAX_WAITING) as usize)),
        pages: Arc::new(Semaphore::new(MAX_PAGES)),
    };
    channel.server = Some(tokio::spawn(accept(listener, tools)));
    Ok(channel)
}

/// Serves every connection to the socket until the channel is dropped.
async fn accept(listener: UnixListener, tools: Tools) {
    let mut connections = JoinSet::new();
    loop {
        let has_room = connections.len() < MAX_CONNECTIONS;
        tokio::select! {
            accepted = listener.accept(), if has_room => match accepted {
                Ok((stream, _)) => {
                    connections.spawn(serve(stream, tools.clone()));
                }
                Err(error) => {
                    eprintln!("cannot accept a tool connection: {error}");
                    // Such as too many open files, which does not pass at once.
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            },
            Some(_) = connections.join_next() => {}
        }
    }
}

async fn serve(stream: UnixStream, tools: Tools) {
    let (read, write) = stream.into_split();
    let transport = AsyncRwTransport::new(read, write).with_max_line_length(MAX_MESSAGE_BYTES);
    // An error here is a client that left or did not speak MCP.
    if let Ok(service) = tools.serve(transport).await {
        let _ = service.waiting().await;
    }
}

/// The MCP server of one channel.
#[derive(Clone)]
struct Tools {
    app: App,
    agent_id: String,
    message_id: Option<String>,
    secret: Option<Secret>,
    outside: Arc<Outside>,
    /// Cancelled as soon as the channel closes. No call does anything after that.
    closed: CancellationToken,
    /// A place for each call that is being handled.
    calls: Arc<Semaphore>,
    /// One for each of those and of the calls that wait for such a place.
    room: Arc<Semaphore>,
    /// One for each page that is being read.
    pages: Arc<Semaphore>,
}

impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("manager", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(definitions()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = request.arguments.unwrap_or_default();
        let name = request.name.as_ref();
        let call_id = context.meta.get(CALL_ID).and_then(Value::as_str);
        let stop = self.closed.child_token();
        // Claude Code can cancel a single call, and the end of its connection does so
        // with all. The call still comes to its own end, so that its step has one.
        let cancelled = async {
            context.ct.cancelled().await;
            stop.cancel();
            future::pending::<Infallible>().await
        };
        let outcome = tokio::select! {
            outcome = self.call(name, arguments, call_id, &stop) => outcome,
            never = cancelled => match never {},
        };
        let result = match outcome {
            Ok(answer) => CallToolResult::success(answer),
            Err(Failure::Refused(code, message)) => {
                let error = json!({ "code": code, "message": message });
                CallToolResult::error(vec![ContentBlock::text(error.to_string())])
            }
            Err(Failure::NoSuchTool) => {
                return Err(ErrorData::invalid_params("There is no such tool.", None));
            }
            // The details go to the log, not to the agent.
            Err(Failure::Internal(error)) => {
                eprintln!("error: {error:#}");
                return Err(ErrorData::internal_error("The tool failed.", None));
            }
        };
        Ok(result.into())
    }
}

fn tool(
    name: &'static str,
    description: &'static str,
    properties: Value,
    required: &[&str],
) -> Tool {
    let schema = json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    });
    let Value::Object(schema) = schema else {
        unreachable!("the schema is written as an object");
    };
    Tool::new(name, description, schema)
}

/// All tools of the app. Which of them an agent is offered is decided by
/// `prompt::tools`, and what it may use by each call.
fn definitions() -> Vec<Tool> {
    vec![
        state::definition(),
        notes::add_definition(),
        notes::outdated_definition(),
        files::read_definition(),
        files::save_definition(),
        files::delete_definition(),
        work::command_definition(),
        work::page_definition(),
    ]
}

/// The schema of the id with which a change is asked for. `also` says what else is a new
/// call, if an agent could take it for the same one.
fn request_id(also: &str) -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": MAX_REQUEST_ID_CHARS,
        "description": format!(
            "A new value for each call{also}. Repeat it only if you got no answer to a call."
        ),
    })
}

/// Why a tool did not do what was asked.
enum Failure {
    /// The agent is told, with a code.
    Refused(&'static str, String),
    NoSuchTool,
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Failure {
        if error.is::<UsedBefore>() {
            let problem = "This request_id was already used for another request. Use a new one.";
            return Failure::Refused("idempotency_conflict", problem.to_owned());
        }
        if let Some(refusal) = error.downcast_ref::<FileError>() {
            return files::refused(refusal);
        }
        match error.downcast_ref::<NoteError>() {
            Some(refusal @ NoteError::TooLong) => invalid(format!(
                "{refusal} Save a longer text as a file with file_save."
            )),
            Some(refusal @ NoteError::Invalid(_)) => invalid(refusal.to_string()),
            Some(refusal) => Failure::Refused(refusal.code(), refusal.to_string()),
            None => Failure::Internal(error),
        }
    }
}

/// An agent has used the id of a request once more, for something else. It travels inside
/// `anyhow::Error`.
#[derive(Debug)]
struct UsedBefore;

impl fmt::Display for UsedBefore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the id of this request was used for another one")
    }
}

impl std::error::Error for UsedBefore {}

fn invalid(message: impl Into<String>) -> Failure {
    Failure::Refused("invalid_arguments", message.into())
}

/// The arguments of a tool. Unknown ones are refused.
fn parse<T: DeserializeOwned>(arguments: JsonObject) -> Result<T, Failure> {
    serde_json::from_value(Value::Object(arguments))
        .map_err(|error| invalid(format!("The arguments are not valid: {error}")))
}

/// How an agent names a section. It has no way to name another one.
#[derive(Clone, Copy, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Place {
    #[default]
    Own,
    General,
}

impl Place {
    const NAMES: [&str; 2] = [Place::Own.name(), Place::General.name()];

    /// Also that of its folder for commands.
    const fn name(self) -> &'static str {
        match self {
            Place::Own => crate::files::OWN,
            Place::General => crate::files::GENERAL,
        }
    }
}

/// How an agent is called for others. One can have the name `operator`, too, and what it
/// says must not count as said by the operator. Nor after it was deleted, which is behind
/// the name then. No name has a space.
fn author(author: &str, name: Option<String>) -> String {
    match name {
        Some(name) if name.split(' ').next() == Some("operator") => format!("agent {name}"),
        Some(name) => name,
        None => author.to_owned(),
    }
}

/// The id of a request as it is stored, from the id of the reply and that of the agent. An
/// agent cannot see which ones it used in other conversations, so each has its own.
const STORED_ID: &str =
    "ifnull((SELECT conversation_id || '/' FROM messages WHERE id = ?2), '') || ?3";

/// Removes what is stored about the requests of a conversation, once that is gone.
pub(crate) fn forget_requests(
    c: &Connection,
    agent_id: &str,
    conversation_id: &str,
) -> rusqlite::Result<usize> {
    c.execute(
        "DELETE FROM tool_receipts WHERE agent_id = ?1 AND request_id GLOB ?2 || '/*'",
        [agent_id, conversation_id],
    )
}

/// A change that is made only once, also if an agent asks for it again in the same
/// conversation.
#[derive(Clone)]
struct Request {
    message_id: Option<String>,
    id: String,
    digest: String,
}

impl Request {
    /// What was answered to it, if it was done before.
    fn answered(&self, c: &Connection, agent_id: &str) -> anyhow::Result<Option<String>> {
        let receipt: Option<(String, String)> = c
            .query_row(
                &format!(
                    "SELECT digest, result FROM tool_receipts
                     WHERE agent_id = ?1 AND request_id = {STORED_ID}"
                ),
                params![agent_id, self.message_id, self.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match receipt {
            Some((digest, _)) if digest != self.digest => Err(UsedBefore.into()),
            receipt => Ok(receipt.map(|(_, result)| result)),
        }
    }

    /// Only if it is done in the same transaction.
    fn keep(&self, c: &Connection, agent_id: &str, result: &str) -> anyhow::Result<()> {
        c.execute(
            &format!(
                "INSERT INTO tool_receipts (agent_id, request_id, digest, result)
                 VALUES (?1, {STORED_ID}, ?4, ?5)"
            ),
            params![agent_id, self.message_id, self.id, self.digest, result],
        )?;
        Ok(())
    }
}

fn session_ended() -> Failure {
    Failure::Refused("closed", "This session has ended.".to_owned())
}

impl Tools {
    /// Handles a call once there is a place for it. `stop` ends the wait and a command.
    async fn call(
        &self,
        name: &str,
        arguments: JsonObject,
        call_id: Option<&str>,
        stop: &CancellationToken,
    ) -> Result<Vec<ContentBlock>, Failure> {
        let Ok(_room) = self.room.try_acquire() else {
            let problem = "Too many calls are waiting. Wait for their answers first.";
            return Err(Failure::Refused("busy", problem.to_owned()));
        };
        let _place = tokio::select! {
            biased;
            () = stop.cancelled() => return Err(session_ended()),
            place = self.calls.acquire() => place.map_err(anyhow::Error::from)?,
        };
        let text = |text| vec![ContentBlock::text(text)];
        let answer = match name {
            "state_read" => self.state_read(arguments).await.map(text),
            files::FILE_READ => self.file_read(arguments, stop).await,
            "note_add" => return self.note_add(arguments).await.map(text),
            "note_outdated" => return self.note_outdated(arguments).await.map(text),
            files::FILE_SAVE => return self.file_save(arguments, stop).await.map(text),
            files::FILE_DELETE => return self.file_delete(arguments).await.map(text),
            work::COMMAND_RUN => {
                return self.command_run(arguments, call_id, stop).await.map(text);
            }
            work::PAGE_READ => return self.page_read(arguments, call_id, stop).await.map(text),
            _ => return Err(Failure::NoSuchTool),
        };
        // The channel may have been dropped while this was read.
        match self.closed.is_cancelled() {
            true => Err(session_ended()),
            false => answer,
        }
    }

    fn section(&self, place: Place) -> Section {
        match place {
            Place::Own => Section::Agent(self.agent_id.clone()),
            Place::General => Section::General,
        }
    }

    /// `arguments` are all that tell this request from another one.
    fn request(&self, tool: &str, id: String, arguments: &Value) -> Result<Request, Failure> {
        if !(1..=MAX_REQUEST_ID_CHARS).contains(&id.chars().count()) {
            return Err(invalid("The request_id must be 1 to 100 characters."));
        }
        Ok(Request {
            message_id: self.message_id.clone(),
            id,
            digest: content_hash(&json!([tool, arguments]).to_string()),
        })
    }

    /// `change` for a request that is done only once. The same one gets the same answer
    /// again, and nothing else happens.
    async fn once<T: Send + 'static>(
        &self,
        request: Request,
        change: impl FnOnce(&Connection, &str) -> anyhow::Result<(Value, T)> + Send + 'static,
        then: impl FnOnce(&Connection, T) + Send + 'static,
    ) -> Result<String, Failure> {
        let change = move |c: &Connection, agent_id: &str| {
            if let Some(result) = request.answered(c, agent_id)? {
                return Ok((result, None));
            }
            let (result, done) = change(c, agent_id)?;
            let result = result.to_string();
            request.keep(c, agent_id, &result)?;
            Ok((result, Some(done)))
        };
        self.change(change, then).await
    }

    /// Runs `change` for the agent in a transaction. It is not run at all if the channel
    /// was dropped before the transaction began. If it has changed something, `then` comes
    /// after the commit and before anybody else uses the database.
    async fn change<T: Send + 'static>(
        &self,
        change: impl FnOnce(&Connection, &str) -> anyhow::Result<(String, Option<T>)> + Send + 'static,
        then: impl FnOnce(&Connection, T) + Send + 'static,
    ) -> Result<String, Failure> {
        let agent_id = self.agent_id.clone();
        let closed = self.closed.clone();
        let result = self
            .app
            .db
            .call(move |c| {
                let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
                // Looked at again: the wait for the database can be long. Only
                // here, so that a transaction that passes has already begun.
                if closed.is_cancelled() {
                    return Ok(None);
                }
                let (result, done) = change(&transaction, &agent_id)?;
                transaction.commit()?;
                if let Some(done) = done {
                    then(c, done);
                }
                Ok(Some(result))
            })
            .await?;
        result.ok_or_else(session_ended)
    }
}
