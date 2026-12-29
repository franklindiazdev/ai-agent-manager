use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Extension, FromRequestParts, Path, Query, State};
use axum::http::header::{
    CONTENT_SECURITY_POLICY, CONTENT_TYPE, SET_COOKIE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::sse::{self, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router, middleware};
use futures_util::stream::{self, Stream, StreamExt};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};
use tokio::task::spawn_blocking;
use tokio::time::{Interval, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::access::{self, Access, AccessError, Folder, Internet, Shown, Site};
use crate::agents::delete;
use crate::agents::draft::{self, Draft, DraftError, Drafts};
use crate::agents::role_file::{RoleFile, content_hash};
use crate::agents::store::{self, Agent, AgentEdit, AgentError, Importable};
use crate::auth::{self, Attempts, Session};
use crate::chat::{self, ChatError, Chats, Conversation, Message};
use crate::commands::{self, Browsers, NoCommands};
use crate::config::Config;
use crate::db::Db;
use crate::documents::{self, Missing};
use crate::events::{Event, Events};
use crate::files;
use crate::notes::{self, Mark, Note, NoteError};
use crate::section::Section;
use crate::ssh;
use crate::steps::{self, StepDetail};
use crate::tools::Queues;

const CONTENT_POLICY: &str = "default-src 'self'; img-src 'self' data:; \
                              style-src 'self' 'unsafe-inline'; frame-ancestors 'none'";

const NOT_BUILT: &str = "<!doctype html>\n<meta charset=\"utf-8\">\n\
                         <title>AI agent manager</title>\n\
                         <p>The web interface has not been built.</p>\n";

/// How long a browser waits before it connects again. Short, so that a restart of
/// the app is over before the page says that there is no connection.
const RECONNECT: Duration = Duration::from_secs(1);

/// What every request handler can reach.
#[derive(Clone)]
pub struct App {
    pub config: Arc<Config>,
    pub db: Db,
    pub events: Events,
    pub chats: Chats,
    pub queues: Queues,
    pub no_commands: NoCommands,
}

/// The compiled web interface.
#[derive(RustEmbed)]
#[folder = "web/dist"]
struct Web;

/// An error answer of the API: `{"code": "...", "message": "..."}`.
#[derive(Debug, Serialize)]
pub struct ApiError {
    #[serde(skip)]
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> ApiError {
        ApiError {
            status,
            code,
            message: message.into(),
        }
    }
}

/// An unexpected failure. The details go to the log, not to the browser.
impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> ApiError {
        eprintln!("error: {error:#}");
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Something went wrong. The server log has the details.",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self)).into_response()
    }
}

/// How often an open event stream looks whether its login still exists.
const RECHECK: Duration = Duration::from_secs(15);

#[derive(Clone)]
struct StreamChecks {
    every: Duration,
    /// Tells open streams to look at once.
    logged_out: watch::Sender<()>,
}

/// Refuses to allow something for commands where they do not work.
fn check_commands(app: &App) -> Result<(), ApiError> {
    match app.no_commands.reason() {
        Some(reason) => Err(ApiError::new(StatusCode::CONFLICT, "no_commands", reason)),
        None => Ok(()),
    }
}

/// Every route, behind the `Host`, `Origin` and login checks.
pub fn router(app: App) -> Router {
    routes(app, RECHECK)
}

/// `router`, with another interval between the login checks of an event stream.
pub fn router_rechecking_every(app: App, every: Duration) -> Router {
    routes(app, every)
}

fn routes(app: App, every: Duration) -> Router {
    let checks = StreamChecks {
        every,
        logged_out: watch::Sender::new(()),
    };
    Router::new()
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/me", get(me))
        .route("/api/events", get(events))
        .route("/api/system", get(system))
        .route("/api/agents", get(list_agents).post(create_agent))
        .route("/api/agents/importable", get(importable_agents))
        .route("/api/agents/import", post(import_agent))
        .route("/api/agents/draft", post(draft_agent))
        .route("/api/agents/{id}", put(update_agent).delete(delete_agent))
        .route("/api/agents/{id}/archive", post(archive_agent))
        .route("/api/agents/{id}/restore", post(restore_agent))
        .route("/api/agents/{id}/access", get(get_access).put(set_access))
        .route("/api/agents/{id}/access/check", post(check_access))
        .route("/api/agents/{id}/home", get(get_home).delete(empty_home))
        .route("/api/agents/{id}/notes", get(list_notes).post(add_note))
        .route("/api/general/notes", get(list_notes).post(add_note))
        .route("/api/notes/{id}", delete(delete_note))
        .route("/api/notes/{id}/mark", post(mark_note))
        .route(
            "/api/agents/{id}/conversations",
            get(list_conversations).post(create_conversation),
        )
        .route(
            "/api/conversations/{id}/messages",
            get(list_messages).post(send_message),
        )
        .route("/api/conversations/{id}/stop", post(stop_reply))
        .route("/api/conversations/{id}/title", put(rename_conversation))
        .route("/api/conversations/{id}", delete(delete_conversation))
        .route("/api/steps/{id}", get(get_step))
        .merge(files::api::routes())
        .merge(ssh::api::routes())
        // Applies to the routes above it, so new routes go above this line.
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(web)
        .layer(Extension(Attempts::default()))
        .layer(Extension(Drafts::default()))
        .layer(Extension(checks))
        // The last layer runs first, and also covers both fallbacks.
        .layer(middleware::from_fn_with_state(app.clone(), auth::guard))
        .with_state(app)
}

/// The request body, or the API's own answer when it is not valid.
fn parsed<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    body.map(|Json(value)| value).map_err(|rejection| {
        ApiError::new(
            rejection.status(),
            "bad_request",
            "The request body is not valid.",
        )
    })
}

#[derive(Deserialize)]
struct Login {
    password: String,
}

async fn login(
    State(app): State<App>,
    Extension(attempts): Extension<Attempts>,
    headers: HeaderMap,
    body: Result<Json<Login>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Login { password } = parsed(body)?;
    if !attempts.allow() {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_attempts",
            "Too many failed attempts. Wait 30 seconds and try again.",
        ));
    }
    let Some(token) = auth::login(&app.db, password).await? else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "wrong_password",
            "Wrong password.",
        ));
    };
    attempts.reset();
    let cookie = auth::session_cookie(&token, &headers);
    Ok((StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]).into_response())
}

async fn logout(
    State(app): State<App>,
    Extension(checks): Extension<StreamChecks>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    auth::logout(&app.db, &headers).await?;
    checks.logged_out.send_replace(());
    let cookie = auth::expired_cookie(&headers);
    Ok((StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]).into_response())
}

async fn me() -> StatusCode {
    StatusCode::NO_CONTENT
}

/// What one open event stream needs.
struct Listener {
    receiver: broadcast::Receiver<Event>,
    db: Db,
    session: Session,
    ticks: Interval,
    logged_out: watch::Receiver<()>,
}

impl Listener {
    /// The next event, or `None` when the stream must end.
    async fn next(&mut self) -> Option<Event> {
        loop {
            tokio::select! {
                // The checks come first, so a busy stream cannot put them off.
                biased;
                _ = self.ticks.tick() => {}
                Ok(()) = self.logged_out.changed() => {}
                // A client that fell behind has lost events. Ending the stream
                // makes the browser reconnect and reload its data.
                event = self.receiver.recv() => return event.ok(),
            }
            match self.session.is_valid(&self.db).await {
                Ok(true) => {}
                Ok(false) => return None,
                Err(error) => {
                    eprintln!("cannot check a login: {error:#}");
                    return None;
                }
            }
        }
    }
}

async fn events(
    State(app): State<App>,
    Extension(checks): Extension<StreamChecks>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<sse::Event, axum::Error>>>, ApiError> {
    // The login check before this handler makes sure there is a session.
    let session = Session::of(&headers).context("an event stream without a session")?;
    // The first tick is immediate, the next ones follow at this interval.
    let mut ticks = tokio::time::interval(checks.every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let listener = Listener {
        receiver: app.events.subscribe(),
        db: app.db,
        session,
        ticks,
        logged_out: checks.logged_out.subscribe(),
    };
    let version = Event::WebVersion { id: page().0 };
    let first = sse::Event::default().retry(RECONNECT).json_data(&version);
    let events = stream::unfold(listener, |mut listener| async move {
        let event = listener.next().await?;
        Some((sse::Event::default().json_data(&event), listener))
    });
    let stream = stream::once(async { first }).chain(events);
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// What this computer can do for agents.
#[derive(Serialize)]
struct System {
    /// Why they cannot run commands, or null if they can.
    commands: Option<String>,
    /// Whether there is a browser that they can use.
    browser: bool,
    /// The programs that are missing to read documents.
    documents: Vec<Missing>,
}

async fn system(State(app): State<App>) -> Result<Json<System>, ApiError> {
    // A folder of the PATH may be on another computer.
    let look = move || System {
        commands: app.no_commands.reason(),
        browser: Browsers::find(&app.config).is_any(),
        documents: documents::missing_programs(&app.config),
    };
    let system = spawn_blocking(look).await.map_err(anyhow::Error::from)?;
    Ok(Json(system))
}

impl IntoResponse for AgentError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            AgentError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            AgentError::NameTaken(_) => (StatusCode::CONFLICT, "name_taken"),
            AgentError::ChangedOutside { .. } => (StatusCode::CONFLICT, "changed_outside"),
            AgentError::Archived => (StatusCode::CONFLICT, "archived"),
            AgentError::NotArchived => (StatusCode::CONFLICT, "not_archived"),
            AgentError::Busy => (StatusCode::CONFLICT, "busy"),
            AgentError::Role(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_role"),
            AgentError::Access(_) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_access"),
            AgentError::AccessChanged => (StatusCode::CONFLICT, "access_changed"),
            AgentError::Io(problem) => {
                eprintln!("error: {problem}");
                (StatusCode::INTERNAL_SERVER_ERROR, "io")
            }
        };
        let error = ApiError::new(status, code, self.to_string());
        match self {
            // The file goes along, so that the operator can compare. The browser
            // cannot read a header, so it also gets the fields, or the reason
            // why there are none.
            AgentError::ChangedOutside {
                current,
                hash,
                role,
            } => {
                let (role, reason) = match role {
                    Ok(role) => (Some(role), None),
                    Err(problem) => (None, Some(problem.to_string())),
                };
                let body = serde_json::json!({
                    "code": error.code,
                    "message": error.message,
                    "current": current,
                    "hash": hash,
                    "role": role,
                    "reason": reason,
                });
                (status, Json(body)).into_response()
            }
            AgentError::Access(AccessError { field, message }) => {
                let body = serde_json::json!({
                    "code": error.code,
                    "message": message,
                    "field": field,
                });
                (status, Json(body)).into_response()
            }
            _ => error.into_response(),
        }
    }
}

async fn list_agents(State(app): State<App>) -> Result<Json<Vec<Agent>>, AgentError> {
    store::list(&app).await.map(Json)
}

async fn importable_agents(State(app): State<App>) -> Result<Json<Vec<Importable>>, AgentError> {
    store::importable(&app).await.map(Json)
}

#[derive(Deserialize)]
struct NewAgent {
    name: String,
    description: String,
    model: Option<String>,
    effort: Option<String>,
    body: String,
    /// Without it, the agent may use nothing.
    access: Option<NewAccess>,
}

async fn create_agent(
    State(app): State<App>,
    body: Result<Json<NewAgent>, JsonRejection>,
) -> Result<Response, Response> {
    let new = parsed(body).map_err(IntoResponse::into_response)?;
    if new.access.as_ref().is_some_and(|access| access.commands) {
        check_commands(&app).map_err(IntoResponse::into_response)?;
    }
    let mut role = RoleFile::new(&new.name, &new.description, new.model.as_deref(), &new.body)
        .map_err(|error| AgentError::from(error).into_response())?;
    role.effort = new.effort;
    let access = match new.access {
        Some(access) => {
            let access = access.parsed().map_err(IntoResponse::into_response)?;
            let access = access::review(&app, access).await;
            Some(access.map_err(IntoResponse::into_response)?)
        }
        None => None,
    };
    let agent = store::create_with(&app, role, access)
        .await
        .map_err(IntoResponse::into_response)?;
    Ok((StatusCode::CREATED, Json(agent)).into_response())
}

#[derive(Deserialize)]
struct Import {
    name: String,
}

async fn import_agent(
    State(app): State<App>,
    body: Result<Json<Import>, JsonRejection>,
) -> Result<Response, Response> {
    let Import { name } = parsed(body).map_err(IntoResponse::into_response)?;
    let agent = store::import(&app, &name)
        .await
        .map_err(IntoResponse::into_response)?;
    Ok((StatusCode::CREATED, Json(agent)).into_response())
}

/// Refusals and failures of Claude keep their code. Anything else is an
/// unexpected failure.
fn draft_error(error: anyhow::Error) -> ApiError {
    let Some(refusal) = error.downcast_ref::<DraftError>() else {
        return error.into();
    };
    let status = match refusal {
        DraftError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
        DraftError::TooMany => StatusCode::TOO_MANY_REQUESTS,
        DraftError::Failed(_) | DraftError::Unusable => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, refusal.code(), refusal.to_string())
}

#[derive(Deserialize)]
struct NewDraft {
    sentence: String,
}

/// Creates nothing. If the browser gives up, this is dropped, and the draft ends.
async fn draft_agent(
    State(app): State<App>,
    Extension(drafts): Extension<Drafts>,
    body: Result<Json<NewDraft>, JsonRejection>,
) -> Result<Json<Draft>, ApiError> {
    let NewDraft { sentence } = parsed_or("invalid_sentence", body)?;
    let draft = draft::draft(&app, &drafts, &sentence).await;
    draft.map(Json).map_err(draft_error)
}

async fn update_agent(
    State(app): State<App>,
    Path(id): Path<String>,
    body: Result<Json<AgentEdit>, JsonRejection>,
) -> Result<Json<Agent>, Response> {
    let edit = parsed(body).map_err(IntoResponse::into_response)?;
    let agent = store::update(&app, &id, edit)
        .await
        .map_err(IntoResponse::into_response)?;
    Ok(Json(agent))
}

async fn archive_agent(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<Json<Agent>, AgentError> {
    store::set_archived(&app, &id, true).await.map(Json)
}

async fn restore_agent(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<Json<Agent>, AgentError> {
    store::set_archived(&app, &id, false).await.map(Json)
}

#[derive(Deserialize)]
struct Deletion {
    /// Whether the file in the agents folder goes too.
    #[serde(default)]
    file: bool,
}

async fn delete_agent(
    State(app): State<App>,
    Path(id): Path<String>,
    deletion: Result<Query<Deletion>, QueryRejection>,
) -> Result<StatusCode, Response> {
    let Query(Deletion { file }) = deletion.map_err(|_| {
        let message = "Say with `file` whether the file goes too: true or false.";
        ApiError::new(StatusCode::BAD_REQUEST, "bad_request", message).into_response()
    })?;
    let deleted = delete::delete(&app, &id, file).await;
    deleted.map_err(IntoResponse::into_response)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `Access` as a request has it.
#[derive(Deserialize)]
struct NewAccess {
    commands: bool,
    internet: Internet,
    /// As the operator has typed them.
    sites: Vec<String>,
    work_dir: PathBuf,
    folders: Vec<Folder>,
    /// Off if the request does not name it.
    #[serde(default)]
    general: bool,
}

impl NewAccess {
    fn parsed(self) -> Result<Access, AgentError> {
        let sites = self.sites.iter().map(|site| Site::parse(site));
        Ok(Access {
            commands: self.commands,
            internet: self.internet,
            sites: sites.collect::<Result<_, _>>()?,
            work_dir: self.work_dir,
            folders: self.folders,
            general: self.general,
            repos: BTreeMap::new(),
        })
    }
}

/// Refusals keep their code. Anything else is an unexpected failure.
fn access_error(error: anyhow::Error) -> Response {
    match error.downcast::<AgentError>() {
        Ok(refusal) => refusal.into_response(),
        Err(error) => ApiError::from(error).into_response(),
    }
}

async fn get_access(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<Json<Shown>, Response> {
    let access = access::get(&app, &id).await.map_err(access_error)?;
    let shown = Shown::new(&app, access).await;
    shown.map(Json).map_err(access_error)
}

async fn set_access(
    State(app): State<App>,
    Path(id): Path<String>,
    body: Result<Json<NewAccess>, JsonRejection>,
) -> Result<Json<Shown>, Response> {
    let new = parsed_or("invalid_access", body).map_err(IntoResponse::into_response)?;
    let access = new.parsed().map_err(IntoResponse::into_response)?;
    // What takes something away has to work always.
    let more = access::gives_commands_more(&app, &id, &access).await;
    if more.map_err(access_error)? {
        check_commands(&app).map_err(IntoResponse::into_response)?;
    }
    let access = access::set(&app, &id, access, false).await;
    let shown = Shown::new(&app, access.map_err(access_error)?).await;
    shown.map(Json).map_err(access_error)
}

/// Accepts the Git repositories as they are in the folders now. It takes no values
/// from the page, which may show old ones.
async fn check_access(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<Json<Shown>, Response> {
    let access = access::look_again(&app, &id).await.map_err(access_error)?;
    let shown = Shown::new(&app, access).await;
    shown.map(Json).map_err(access_error)
}

/// The size of what the commands of an agent see as their home.
#[derive(Serialize)]
struct Home {
    bytes: u64,
}

/// Runs something about the home of an agent, which may also be archived. Not where
/// the database is used, because a home can have many files.
async fn with_home<T: Send + 'static>(
    app: &App,
    id: String,
    action: impl FnOnce(&Config, &str) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, Response> {
    // Only to make sure that there is such an agent.
    access::get(app, &id).await.map_err(access_error)?;
    let config = app.config.clone();
    let done = spawn_blocking(move || action(&config, &id)).await;
    done.map_err(anyhow::Error::from)
        .flatten()
        .map_err(|error| ApiError::from(error).into_response())
}

async fn get_home(State(app): State<App>, Path(id): Path<String>) -> Result<Json<Home>, Response> {
    // Ends when the browser does not wait any more.
    let stop = CancellationToken::new();
    let _stops_when_dropped = stop.clone().drop_guard();
    let measure = move |config: &Config, id: &str| commands::home_size(config, id, &stop);
    let bytes = with_home(&app, id, measure).await?;
    Ok(Json(Home { bytes }))
}

async fn empty_home(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<StatusCode, Response> {
    if with_home(&app, id, commands::empty_home).await? {
        return Ok(StatusCode::NO_CONTENT);
    }
    let message = "A command of this agent is running. Stop it, or wait until it has ended.";
    Err(ApiError::new(StatusCode::CONFLICT, "busy", message).into_response())
}

/// Refusals keep their code. Anything else is an unexpected failure.
fn note_error(error: anyhow::Error) -> ApiError {
    let Some(refusal) = error.downcast_ref::<NoteError>() else {
        return error.into();
    };
    let status = match refusal {
        NoteError::NoAgent | NoteError::NoNote => StatusCode::NOT_FOUND,
        NoteError::Archived => StatusCode::CONFLICT,
        // Only for agents, which do not come this way.
        NoteError::NotYours | NoteError::GeneralOff => StatusCode::FORBIDDEN,
        NoteError::TooLong | NoteError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
    };
    ApiError::new(status, refusal.code(), refusal.to_string())
}

/// `parsed`, with this code for a body with the wrong fields.
pub(crate) fn parsed_or<T>(
    code: &'static str,
    body: Result<Json<T>, JsonRejection>,
) -> Result<T, ApiError> {
    parsed(body).map_err(|mut error| {
        if error.status == StatusCode::UNPROCESSABLE_ENTITY {
            error.code = code;
        }
        error
    })
}

/// For a route with the id of an agent, its section, and for one without it General. It
/// takes every `{id}` for that of an agent, so it is not for the routes of one note or file.
impl<S: Send + Sync> FromRequestParts<S> for Section {
    type Rejection = PathRejection;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Section, PathRejection> {
        let id = Option::<Path<String>>::from_request_parts(parts, state).await?;
        Ok(id.map_or(Section::General, |Path(id)| Section::Agent(id)))
    }
}

/// How many notes a page has, unless the request says otherwise.
const NOTES_PAGE: u32 = 50;

#[derive(Deserialize)]
struct Page {
    before: Option<String>,
    limit: Option<u32>,
}

async fn list_notes(
    State(app): State<App>,
    section: Section,
    page: Result<Query<Page>, QueryRejection>,
) -> Result<Json<Vec<Note>>, ApiError> {
    let Query(page) = page.map_err(|_| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_note",
            "The limit must be from 1 to 200.",
        )
    })?;
    let limit = page.limit.unwrap_or(NOTES_PAGE);
    let notes = notes::list(&app, &section, page.before.as_deref(), limit).await;
    notes.map(Json).map_err(note_error)
}

#[derive(Deserialize)]
struct NewNote {
    body: String,
}

async fn add_note(
    State(app): State<App>,
    section: Section,
    body: Result<Json<NewNote>, JsonRejection>,
) -> Result<(StatusCode, Json<Note>), ApiError> {
    let NewNote { body } = parsed_or("invalid_note", body)?;
    let note = notes::add(&app, &section, &body).await;
    let note = note.map_err(note_error)?;
    Ok((StatusCode::CREATED, Json(note)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewMark {
    /// Null removes the mark. It must be there, because an older page sends
    /// something else, which must not remove one.
    #[serde(deserialize_with = "Option::deserialize")]
    mark: Option<Mark>,
    now: Option<String>,
}

async fn mark_note(
    State(app): State<App>,
    Path(id): Path<String>,
    body: Result<Json<NewMark>, JsonRejection>,
) -> Result<Json<Note>, ApiError> {
    let NewMark { mark, now } = parsed_or("invalid_note", body)?;
    let note = notes::mark(&app, &id, mark, now.as_deref()).await;
    note.map(Json).map_err(note_error)
}

async fn delete_note(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    notes::delete(&app, &id).await.map_err(note_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Refusals keep their code, also those of an agent's file. Anything else is an
/// unexpected failure.
fn chat_error(error: anyhow::Error) -> Response {
    let error = match error.downcast::<AgentError>() {
        Ok(refusal) => return refusal.into_response(),
        Err(error) => error,
    };
    let Some(refusal) = error.downcast_ref::<ChatError>() else {
        return ApiError::from(error).into_response();
    };
    let status = match refusal {
        ChatError::NoAgent | ChatError::NoConversation => StatusCode::NOT_FOUND,
        ChatError::Archived | ChatError::Busy => StatusCode::CONFLICT,
        ChatError::TooManyReplies => StatusCode::TOO_MANY_REQUESTS,
        ChatError::TitleTooLong | ChatError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
    };
    ApiError::new(status, refusal.code(), refusal.to_string()).into_response()
}

async fn list_conversations(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<Json<Vec<Conversation>>, Response> {
    let conversations = chat::list(&app, &id).await;
    conversations.map(Json).map_err(chat_error)
}

async fn create_conversation(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Conversation>), Response> {
    let conversation = chat::create(&app, &id).await.map_err(chat_error)?;
    Ok((StatusCode::CREATED, Json(conversation)))
}

async fn list_messages(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<Json<Vec<Message>>, Response> {
    let messages = chat::messages(&app, &id).await;
    messages.map(Json).map_err(chat_error)
}

#[derive(Deserialize)]
struct NewMessage {
    text: String,
}

/// The answer to a message that was accepted.
#[derive(Serialize)]
struct Accepted {
    /// The reply, which is written from now on.
    message_id: String,
}

async fn send_message(
    State(app): State<App>,
    Path(id): Path<String>,
    body: Result<Json<NewMessage>, JsonRejection>,
) -> Result<(StatusCode, Json<Accepted>), Response> {
    let body = parsed_or("invalid_message", body);
    let NewMessage { text } = body.map_err(IntoResponse::into_response)?;
    let message_id = chat::send(&app, &id, text).await.map_err(chat_error)?;
    Ok((StatusCode::ACCEPTED, Json(Accepted { message_id })))
}

async fn stop_reply(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<StatusCode, Response> {
    chat::stop(&app, &id).await.map_err(chat_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct NewTitle {
    /// Null removes the title. It must be there, so that nothing else does.
    #[serde(deserialize_with = "Option::deserialize")]
    title: Option<String>,
}

async fn rename_conversation(
    State(app): State<App>,
    Path(id): Path<String>,
    body: Result<Json<NewTitle>, JsonRejection>,
) -> Result<Json<Conversation>, Response> {
    let body = parsed_or("invalid_title", body);
    let NewTitle { title } = body.map_err(IntoResponse::into_response)?;
    let conversation = chat::rename(&app, &id, title.as_deref()).await;
    conversation.map(Json).map_err(chat_error)
}

async fn delete_conversation(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<StatusCode, Response> {
    chat::delete(&app, &id).await.map_err(chat_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_step(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<Json<StepDetail>, ApiError> {
    let step = steps::detail(&app, &id).await?;
    step.map(Json)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found", "There is no such step."))
}

async fn method_not_allowed() -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "This method is not allowed here.",
    )
}

/// The id of the web interface, and its page with this id, by which a page that is
/// still open after an update can tell that it is an older one.
fn page() -> (String, String) {
    let page = Web::get("index.html").map_or(NOT_BUILT.as_bytes().into(), |file| file.data);
    let page = String::from_utf8_lossy(&page);
    // It names the other files, and their names change with their content.
    let id = content_hash(&page);
    let own = format!("<meta name=\"web-version\" content=\"{id}\"><meta");
    let page = page.replacen("<meta", &own, 1);
    (id, page)
}

/// The cookie in which a browser keeps the palette that the operator chose there. Browsers
/// share cookies between the programs of one computer, so its name begins like the one of
/// the login.
const PALETTE_COOKIE: &str = "am_palette";

/// The page in the palette of the browser, so that it never shows in other colours first.
/// Only a name gets in there: a few lower-case letters.
fn in_palette(page: String, headers: &HeaderMap) -> String {
    let is_name = |name: &str| {
        (1..=20).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_lowercase())
    };
    match auth::cookie_value(headers, PALETTE_COOKIE) {
        Some(name) if is_name(name) => {
            page.replacen("<html", &format!("<html data-palette=\"{name}\""), 1)
        }
        _ => page,
    }
}

/// Everything without a route: the web interface, or 404 under `/api`.
async fn web(method: Method, uri: Uri, headers: HeaderMap) -> Result<Response, ApiError> {
    if auth::is_api(uri.path()) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "Not found.",
        ));
    }
    if method != Method::GET && method != Method::HEAD {
        return Err(method_not_allowed().await);
    }
    // Unknown paths get the page, which does its own routing.
    let path = uri.path().trim_start_matches('/');
    let file = Web::get(path).filter(|_| path != "index.html");
    let (content_type, body) = match file {
        Some(file) => (file.metadata.mimetype().to_owned(), file.data),
        None => {
            let page = in_palette(page().1, &headers);
            ("text/html".to_owned(), page.into_bytes().into())
        }
    };
    let headers = [
        (CONTENT_TYPE, content_type),
        (CONTENT_SECURITY_POLICY, CONTENT_POLICY.to_owned()),
        (X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
    ];
    Ok((headers, body).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::COOKIE;

    /// Also true where the web interface is not built, and the page has no `<html`.
    #[test]
    fn only_a_name_gets_into_the_page() {
        let page = "<!doctype html><html lang=\"en\"><head></head><html>";
        let shown = |cookie: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(COOKIE, cookie.parse().unwrap());
            in_palette(page.to_owned(), &headers)
        };

        assert_eq!(
            shown("am_session=x; am_palette=midnight"),
            "<!doctype html><html data-palette=\"midnight\" lang=\"en\"><head></head><html>"
        );
        for cookie in [
            "am_palette=",
            "am_palette=Sand",
            "am_palette=sand2",
            "am_palette=a\"><script>",
            "am_palette=abcdefghijklmnopqrstu",
            "palette=midnight",
        ] {
            assert_eq!(shown(cookie), page, "{cookie}");
        }
        assert_eq!(in_palette(page.to_owned(), &HeaderMap::new()), page);
    }
}
