//! Runs Claude Code in a sandbox: once for each turn of a conversation, whose
//! text is passed on while it arrives, or for a single question without an agent.
//!
//! What comes out of the sandbox is not trusted: it has limits, and the secret
//! is removed from every error text.

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::process::{ChildStderr, ChildStdout};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet, spawn_blocking};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::prompt::{managed, tools};
use super::stream::{Answer, Line, Transcript};
use crate::access::{Access, usable_folders};
use crate::agents::role_file::RoleFile;
use crate::api::App;
use crate::commands::browser;
use crate::run_folder::{self, RunFolder};
use crate::sandbox::{self, Gate, PROXY_SOCKET, Reach, Sandbox, SandboxSpec, Secret};
use crate::ssh;
use crate::tools::{Channel, SessionContext, open_channel};
use crate::words;
use crate::zone::Zone;

/// The levels of `--effort` that the app offers.
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// What Claude Code says when it cannot resume a session.
const NO_SESSION: &str = "No conversation found with session ID";
/// The configuration folder of Claude Code, in the folder of an agent.
const CLAUDE_DIR: &str = "claude";
/// The way from there to its sessions. The last name stands for the folder that it
/// works in, `/work`.
const SESSIONS: [&str; 2] = ["projects", "-work"];

/// Parts of the reply that may wait for the receiver. Above that, the program
/// waits too.
const WAITING_EVENTS: usize = 16;
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// How much of the error output is kept.
const MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_ERROR_CHARS: usize = 2000;
/// How long the process may go on after its `result` line.
const EXIT_TIME: Duration = Duration::from_secs(5);
/// How long to wait for the end of a process that was killed.
const KILL_TIME: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug)]
pub enum SessionRef {
    New(Uuid),
    Resume(Uuid),
}

pub struct TurnRequest {
    pub agent_id: String,
    pub role: RoleFile,
    /// What the agent may use now.
    pub access: Access,
    /// The reply that this turn writes.
    pub message_id: String,
    pub message: String,
    pub session: SessionRef,
    pub time_limit: Duration,
}

/// `Ended` is always the last event, and comes exactly once.
#[derive(Debug)]
pub enum TurnEvent {
    /// The next part of a preview of the reply. If the connection to Claude
    /// breaks, parts may be missing or come twice. Keep [`TurnResult::text`].
    Text(String),
    /// The agent calls a tool, after all of the text so far. The input is JSON,
    /// unless it was so long that it was cut.
    Call {
        id: String,
        name: String,
        input: String,
    },
    /// What the tool answered to the call with this id. A long text is cut.
    Returned {
        id: String,
        failed: bool,
        text: String,
    },
    Ended(Result<TurnResult, TurnError>),
}

#[derive(Debug, PartialEq)]
pub struct TurnResult {
    /// The complete reply. This is what to keep, and not the preview.
    pub text: String,
    /// For each call the length of `text` before it, in UTF-16 units.
    pub places: Vec<(String, usize)>,
    pub cost_usd: f64,
    /// The whole turn, with its preparation.
    pub duration_ms: u64,
}

#[derive(Debug, PartialEq)]
pub enum TurnError {
    /// The session to resume does not exist any more.
    SessionMissing,
    /// Claude's own explanation.
    Claude(String),
    /// The API does not know the model of the agent, or the account may not use
    /// it. With the name that it has in the settings of the agent.
    ModelRefused(String),
    /// With the time that it had.
    TimedOut(Duration),
    Stopped,
    /// Claude Code could not start, or ended without a result.
    Crashed(String),
    /// The operator has not entered a token yet.
    NoToken,
}

/// For the operator. Claude's own explanation stays as it is.
impl fmt::Display for TurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionMissing => f.write_str("Claude has lost this conversation."),
            Self::Claude(explanation) => f.write_str(explanation),
            Self::ModelRefused(model) => write!(
                f,
                "Claude refused the model \"{model}\". It does not exist, or your account has no \
                 access to it. Change the model in Settings."
            ),
            Self::TimedOut(limit) => {
                let limit = words::time(*limit);
                write!(f, "The reply took longer than {limit} and was stopped.")
            }
            Self::Stopped => f.write_str("The reply was stopped."),
            Self::Crashed(problem) => write!(f, "The reply ended unexpectedly: {problem}"),
            Self::NoToken => f.write_str(
                "There is no Claude token yet. Run `ai-agent-manager init` and enter one.",
            ),
        }
    }
}

/// Runs one turn in a task of its own, so it needs a runtime. The time limit and
/// `stop` cover all of it. When `Ended` arrives, the processes of the turn have
/// been ended and its tools are closed.
///
/// Dropping the receiver ends the turn and everything that it started.
pub fn run_turn(app: &App, req: TurnRequest, stop: CancellationToken) -> mpsc::Receiver<TurnEvent> {
    let (events, receiver) = mpsc::channel(WAITING_EVENTS);
    let app = app.clone();
    tokio::spawn(async move {
        let outcome = turn(&app, &req, &stop, &events).await;
        // Fails if the receiver was dropped.
        let _ = events.send(TurnEvent::Ended(outcome)).await;
    });
    receiver
}

async fn turn(
    app: &App,
    req: &TurnRequest,
    stop: &CancellationToken,
    events: &mpsc::Sender<TurnEvent>,
) -> Result<TurnResult, TurnError> {
    let started = Instant::now();
    let interruption = async {
        tokio::select! {
            () = stop.cancelled() => TurnError::Stopped,
            // Nobody will see the reason.
            () = events.closed() => TurnError::Stopped,
            () = sleep(req.time_limit) => TurnError::TimedOut(req.time_limit),
        }
    };
    let mut channel = None;
    let finished = run_claude(
        app,
        |secret| turn_job(app, req, secret, stop.child_token(), &mut channel),
        interruption,
        Some(events),
    );
    let finished = finished.await;
    if let Some(channel) = channel {
        channel.close().await;
    }
    let finished = finished?;
    Ok(TurnResult {
        text: finished.text,
        places: finished.places,
        cost_usd: finished.cost_usd,
        duration_ms: started.elapsed().as_millis() as u64,
    })
}

/// Asks Claude one question, without an agent, its tools or a conversation.
/// Returns the answer in the form that `schema` describes, or null if Claude gave
/// none. Nobody has checked it further.
///
/// Everyone on this computer can read `system_prompt` and `schema` while it runs.
/// Only the message is private.
///
/// When this returns, nothing is left of the run, unless its folder takes more
/// than a second to remove. Dropping the future ends the run too, and what is left
/// of it is gone a moment later.
pub async fn run_once(
    app: &App,
    system_prompt: &str,
    message: &str,
    schema: Value,
    time_limit: Duration,
) -> Result<Value, TurnError> {
    let stop = CancellationToken::new();
    let _stops_when_dropped = stop.clone().drop_guard();
    let app = app.clone();
    let arguments = once_arguments(system_prompt, &schema);
    let message = message.to_owned();
    // In a task of its own, which cleans up even if nobody waits any more.
    let run = tokio::spawn(async move {
        let interruption = async {
            tokio::select! {
                () = stop.cancelled() => TurnError::Stopped,
                () = sleep(time_limit) => TurnError::TimedOut(time_limit),
            }
        };
        let mut folder = None;
        let job = async |_| {
            let proxy = Path::new(run_folder::CHANNEL).join(PROXY_SOCKET);
            let folder = folder
                .insert(RunFolder::create(&app.config, &proxy)?)
                .path();
            let channel_dir = folder.join(run_folder::CHANNEL);
            create_private(&channel_dir)?;
            Ok(Job {
                spec: sandbox_spec(&app, folder, channel_dir)?,
                arguments,
                message,
                model: None,
                resumes: false,
                over: CancellationToken::new(),
            })
        };
        let finished = run_claude(&app, job, interruption, None).await;
        if let Some(mut folder) = folder {
            folder.remove().await;
        }
        finished.map(|finished| finished.structured_output)
    });
    // It is never cancelled, so the only error is a panic.
    run.await
        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))
}

/// What Claude Code is started with.
struct Job {
    spec: SandboxSpec,
    arguments: Vec<OsString>,
    message: String,
    /// What the settings of the agent call its model. `None` without an agent.
    model: Option<String>,
    /// It goes on with a session, which may be missing.
    resumes: bool,
    /// Cancelled once Claude Code has given its answer or is to end, and always before
    /// its processes have ended, which can take a while. Its tools do nothing from then
    /// on.
    over: CancellationToken,
}

/// A run that went well.
struct Finished {
    text: String,
    places: Vec<(String, usize)>,
    /// Null if there was none.
    structured_output: Value,
    cost_usd: f64,
}

/// Runs Claude Code from its preparation to its end, unless `interruption` gives
/// a reason to end it before. Afterwards its processes have been ended, and the
/// caller can close what `job` has opened.
///
/// `job` prepares it, and gets what Claude Code logs in with.
async fn run_claude<Preparing: Future<Output = anyhow::Result<Job>>>(
    app: &App,
    job: impl FnOnce(Secret) -> Preparing,
    interruption: impl Future<Output = TurnError>,
    events: Option<&mpsc::Sender<TurnEvent>>,
) -> Result<Finished, TurnError> {
    tokio::pin!(interruption);
    let secret = read_secret(&app.config.claude_token_file())
        .map_err(|error| TurnError::Crashed(format!("{error:#}")))?
        .ok_or(TurnError::NoToken)?;
    // Every text from elsewhere passes through this before it leaves.
    let clean = |text: &str| -> String {
        let text = secret.hide_in(text);
        text.trim().chars().take(MAX_ERROR_CHARS).collect()
    };

    let mut run = tokio::select! {
        biased;
        reason = &mut interruption => return Err(reason),
        job = job(secret.clone()) => {
            job.and_then(|job| Run::start(job, &secret))
                .map_err(|error| TurnError::Crashed(clean(&format!("{error:#}"))))?
        }
    };
    let followed = tokio::select! {
        biased;
        reason = &mut interruption => Err(reason),
        followed = run.follow(&secret, events) => followed,
    };
    let (status, stderr) = run.end().await;

    let (error, text): (fn(String) -> TurnError, String) = match (run.answer.take(), followed) {
        // An answer counts, however its process ended.
        (Some(answer), _) => match answer.reply {
            Err(text) => match run.model.take() {
                // Claude's own explanation names an option of the command line.
                Some(model) if answer.model_refused => (TurnError::ModelRefused, model),
                _ => (TurnError::Claude, text),
            },
            Ok(text) => {
                return Ok(Finished {
                    text,
                    places: answer.places,
                    structured_output: answer.structured_output,
                    cost_usd: answer.cost_usd,
                });
            }
        },
        (None, Err(reason)) => return Err(reason),
        (None, Ok(())) => {
            let text = crash_text(&secret, &stderr, &run.unreadable, status);
            (TurnError::Crashed, text)
        }
    };
    let missing = run.session_missing || [&text, &stderr].iter().any(|t| t.contains(NO_SESSION));
    if run.resumes && missing {
        return Err(TurnError::SessionMissing);
    }
    Err(error(clean(&text)))
}

/// Read for each turn, so that the token can be entered or replaced while the
/// app runs. `None` if there is none yet.
pub(crate) fn read_secret(file: &Path) -> anyhow::Result<Option<Secret>> {
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", file.display()));
        }
    };
    Secret::parse(&text).with_context(|| {
        let file = file.display();
        format!("cannot use {file}, run `ai-agent-manager init` again")
    })
}

fn agent_home(app: &App, agent_id: &str) -> PathBuf {
    app.config.data_dir.join("agents").join(agent_id)
}

/// Removes what Claude Code keeps of a session, which no turn may be using. Fine if
/// there is nothing. Not for an async thread.
pub fn remove_session(app: &App, agent_id: &str, session: Uuid) -> anyhow::Result<()> {
    let claude_dir = agent_home(app, agent_id).join(CLAUDE_DIR);
    // The folder has what did not fit in the file. It goes first, because the
    // conversation can go on as long as the file is there.
    let names = [session.to_string(), format!("{session}.jsonl")];
    run_folder::remove_inside(&claude_dir, &SESSIONS, &names).with_context(|| {
        let dir = claude_dir.display();
        format!("cannot remove the session {session} from {dir}")
    })
}

/// Opens what the turn needs. The tools go to `channel`, to be closed after it.
async fn turn_job(
    app: &App,
    req: &TurnRequest,
    secret: Secret,
    over: CancellationToken,
    channel: &mut Option<Channel>,
) -> anyhow::Result<Job> {
    let home = agent_home(app, &req.agent_id);
    let context = SessionContext {
        agent_id: req.agent_id.clone(),
        message_id: Some(req.message_id.clone()),
        secret: Some(secret),
        stop: over.clone(),
    };
    let channel = channel.insert(open_channel(app, context).await?);
    let (config, access) = (app.config.clone(), req.access.clone());
    // A folder on another computer can take very long to answer.
    let folders = spawn_blocking(move || usable_folders(&config, &access)).await?;
    // Asked once, because it can change: what the agent is told has to fit its tools.
    let tools = tools(&req.access, app.no_commands.reason().is_none());
    let grant = ssh::grant(app, &req.agent_id).await?;
    let servers = grant.map(|grant| grant.servers).unwrap_or_default();
    let servers: Vec<String> = servers.iter().map(|it| it.login.to_string()).collect();
    let managed = managed(&req.access, &folders, &tools, browser().is_some(), &servers);
    write_json(
        &channel.dir.join("agents.json"),
        &agents_json(&req.role, &tools, &managed),
    )?;
    write_json(&channel.dir.join("mcp.json"), &mcp_json())?;
    Ok(Job {
        spec: sandbox_spec(app, &home, channel.dir.clone())?,
        arguments: arguments(req, &tools),
        message: req.message.clone(),
        model: Some(req.role.model.as_deref().unwrap_or("Default").to_owned()),
        resumes: matches!(req.session, SessionRef::Resume(_)),
        over,
    })
}

/// A sandbox with its working and configuration folders in `home`.
fn sandbox_spec(app: &App, home: &Path, channel_dir: PathBuf) -> anyhow::Result<SandboxSpec> {
    let (workspace, claude_dir) = (home.join("work"), home.join(CLAUDE_DIR));
    create_private(&workspace)?;
    create_private(&claude_dir)?;
    Ok(SandboxSpec {
        claude_bin: app.config.claude_bin.clone(),
        self_bin: app.config.self_bin.clone(),
        workspace,
        claude_dir,
        channel_dir,
        time_zone: Zone::current().into_variable(),
    })
}

/// Creates the folder if need be. Nobody else may look into it.
fn create_private(dir: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    fs::set_permissions(dir, Permissions::from_mode(0o700))
        .with_context(|| format!("cannot set permissions on {}", dir.display()))
}

fn write_json(path: &Path, value: &Value) -> anyhow::Result<()> {
    fs::write(path, value.to_string()).with_context(|| format!("cannot write {}", path.display()))
}

/// The agent as Claude Code reads it from the file given with `--agents`. Its
/// effort is missing: see [`effort`].
fn agents_json(role: &RoleFile, tools: &[&str], managed: &str) -> Value {
    let mut agent = json!({
        "description": role.description,
        "tools": tools,
        "prompt": format!("{}\n\n{managed}", role.body.trim_end()),
    });
    if let Some(model) = &role.model {
        agent["model"] = json!(model);
    }
    json!({ &role.name: agent })
}

/// The effort of the agent, for `--effort`. In the file of `--agents` it does
/// nothing for the agent that Claude Code runs as, and an unknown level there
/// keeps Claude Code from starting.
///
/// `None` for the default of the model, also if the level is unknown: the text
/// comes from a file, and only a known level may become an argument.
fn effort(role: &RoleFile) -> Option<&'static str> {
    let effort = role.effort.as_deref()?;
    // Claude Code ignores the case, too.
    EFFORTS
        .into_iter()
        .find(|level| level.eq_ignore_ascii_case(effort))
}

/// The only MCP server: the tools of the app, through the channel.
fn mcp_json() -> Value {
    json!({ "mcpServers": { "manager": {
        "type": "stdio",
        "command": "/opt/ai-agent-manager",
        "args": ["mcp", "/run/manager/tools.sock"],
    }}})
}

/// Everyone on this computer can read these, so they hold neither the message
/// nor the role.
fn arguments(req: &TurnRequest, tools: &[&str]) -> Vec<OsString> {
    let (session, id) = match req.session {
        SessionRef::New(id) => ("--session-id", id),
        SessionRef::Resume(id) => ("--resume", id),
    };
    let mut arguments = vec!["-p", "--agent", &req.role.name];
    arguments.extend(["--agents", "/run/manager/agents.json"]);
    arguments.extend(["--restricted", "--strict-mcp-config"]);
    arguments.extend(["--mcp-config", "/run/manager/mcp.json"]);
    arguments.push("--allowedTools");
    arguments.extend(tools);
    arguments.extend(["--permission-prompts", "none", "--disable-slash-commands"]);
    arguments.extend(["--system-prompt-snapshot", "off"]);
    let effort = effort(&req.role).map(|level| format!("--effort={level}"));
    arguments.extend(effort.as_deref());
    arguments.extend(["--output-format", "stream-json"]);
    arguments.extend(["--verbose", "--include-partial-messages"]);
    let id = id.to_string();
    arguments.extend([session, &id]);
    arguments.into_iter().map(OsString::from).collect()
}

/// For `run_once`. Everyone on this computer can read these.
fn once_arguments(system_prompt: &str, schema: &Value) -> Vec<OsString> {
    let schema = schema.to_string();
    let mut arguments = vec!["-p", "--system-prompt", system_prompt];
    // Neither built-in tools nor, without `--mcp-config`, any others.
    arguments.extend(["--tools", ""]);
    arguments.extend(["--json-schema", &schema]);
    arguments.extend(["--no-session-persistence"]);
    arguments.extend(["--restricted", "--strict-mcp-config"]);
    arguments.extend(["--permission-prompts", "none", "--disable-slash-commands"]);
    arguments.extend(["--output-format", "stream-json", "--verbose"]);
    arguments.into_iter().map(OsString::from).collect()
}

/// Claude Code at work. The fields are dropped in this order, so the program
/// ends before what it uses is closed.
struct Run {
    sandbox: Sandbox,
    stdout: BufReader<ChildStdout>,
    /// Gives the last part of the error output, once that has ended.
    stderr: JoinHandle<String>,
    /// Serve the proxy and write the message.
    _helpers: JoinSet<()>,
    /// See [`Job::model`].
    model: Option<String>,
    /// See [`Job::resumes`].
    resumes: bool,
    /// See [`Job::over`].
    over: CancellationToken,
    answer: Option<Answer>,
    /// The last line of output that was not JSON.
    unreadable: String,
    /// One of those lines said so.
    session_missing: bool,
}

impl Run {
    fn start(job: Job, secret: &Secret) -> anyhow::Result<Run> {
        let mut helpers = JoinSet::new();
        // The sandbox does not start without it.
        let proxy = UnixListener::bind(job.spec.channel_dir.join(PROXY_SOCKET))
            .context("cannot listen for the proxy")?;
        let allowed = sandbox::ALLOWED.iter().map(|target| target.to_string());
        let gate = Gate::new(Reach::Exactly(allowed.collect()), Vec::new());
        helpers.spawn(sandbox::serve_proxy(proxy, Arc::new(gate)));

        let mut command = sandbox::command(&job.spec, secret, &job.arguments);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut sandbox = sandbox::start(command).context("cannot start Claude Code")?;
        let pipes = "the streams of the program are pipes";
        let mut stdin = sandbox.stdin.take().context(pipes)?;
        let stdout = sandbox.stdout.take().context(pipes)?;
        let stderr = sandbox.stderr.take().context(pipes)?;
        // The first line keeps a message that starts with `/` from being a command.
        let input = format!("Message from the operator:\n{}", job.message);
        // While the output is read, or a long message could block both sides.
        helpers.spawn(async move {
            // Fails if the program ends first. Its output then says why.
            let _ = stdin.write_all(input.as_bytes()).await;
        });
        Ok(Run {
            sandbox,
            stdout: BufReader::new(stdout),
            stderr: tokio::spawn(last_part(stderr)),
            _helpers: helpers,
            model: job.model,
            resumes: job.resumes,
            over: job.over,
            answer: None,
            unreadable: String::new(),
            session_missing: false,
        })
    }

    /// Passes the text, and the calls without the secret, on up to the `result` line,
    /// which goes to `answer`. Then waits for the end of the process, but after an
    /// answer not for long.
    async fn follow(
        &mut self,
        secret: &Secret,
        events: Option<&mpsc::Sender<TurnEvent>>,
    ) -> Result<(), TurnError> {
        let mut transcript = Transcript::new(secret);
        let mut buffer = Vec::new();
        while self.answer.is_none() && self.next_line(&mut buffer).await? {
            for line in transcript.read(&mut buffer) {
                let event = match line {
                    Line::Text(text) => TurnEvent::Text(text),
                    Line::Call { id, name, input } => TurnEvent::Call { id, name, input },
                    Line::Returned { id, failed, text } => TurnEvent::Returned { id, failed, text },
                    Line::Result(answer) => {
                        self.answer = Some(answer);
                        continue;
                    }
                    Line::Unreadable => {
                        self.unreadable = String::from_utf8_lossy(&buffer).into_owned();
                        self.session_missing |= self.unreadable.contains(NO_SESSION);
                        continue;
                    }
                    Line::TooLong => {
                        let problem = "the reply is longer than 1 MiB, so it was stopped";
                        return Err(TurnError::Crashed(problem.to_owned()));
                    }
                };
                if let Some(events) = events {
                    let sent = events.send(event).await;
                    sent.map_err(|_| TurnError::Stopped)?;
                }
            }
        }
        // Whatever a tool did from here on, the reply would not have it.
        self.over.cancel();
        if self.answer.is_some() {
            let _ = timeout(EXIT_TIME, self.exit()).await;
        } else {
            self.exit().await;
        }
        Ok(())
    }

    /// Puts the next line of output in `line`. `false` at the end.
    async fn next_line(&mut self, line: &mut Vec<u8>) -> Result<bool, TurnError> {
        line.clear();
        // One more, for the end of the line.
        let mut limited = (&mut self.stdout).take(MAX_LINE_BYTES as u64 + 1);
        let read = limited.read_until(b'\n', line).await;
        read.map_err(|error| TurnError::Crashed(format!("cannot read the output: {error}")))?;
        if line.len() > MAX_LINE_BYTES && !line.ends_with(b"\n") {
            let problem = "Claude Code wrote a line of more than 16 MiB";
            return Err(TurnError::Crashed(problem.to_owned()));
        }
        Ok(!line.is_empty())
    }

    /// Waits until the process has ended by itself.
    async fn exit(&mut self) {
        // With a full pipe, it would wait for a reader instead of ending.
        let _ = tokio::io::copy_buf(&mut self.stdout, &mut tokio::io::sink()).await;
        let _ = self.sandbox.wait().await;
    }

    /// Ends what still runs, first of all the calls of the tools. Returns how the
    /// process ended and the last part of its error output.
    async fn end(&mut self) -> (Option<ExitStatus>, String) {
        self.over.cancel();
        self.sandbox.kill();
        // Both come at once after a kill, unless the system holds the process.
        let ending = async {
            let status = self.sandbox.wait().await.ok();
            (status, (&mut self.stderr).await.unwrap_or_default())
        };
        timeout(KILL_TIME, ending).await.unwrap_or_default()
    }
}

/// Reads the error output to its end, so that the program never waits for a
/// reader, and returns the last part.
async fn last_part(mut stderr: ChildStderr) -> String {
    let mut kept = Vec::new();
    let mut shortened = false;
    let mut buffer = [0; 8 * 1024];
    while let Ok(read @ 1..) = stderr.read(&mut buffer).await {
        kept.extend_from_slice(&buffer[..read]);
        if let Some(excess @ 1..) = kept.len().checked_sub(MAX_STDERR_BYTES) {
            kept.drain(..excess);
            shortened = true;
        }
    }
    if shortened {
        // Only whole lines, because half of the secret would not be recognised.
        let line_end = kept.iter().position(|byte| *byte == b'\n');
        kept.drain(..line_end.map_or(kept.len(), |end| end + 1));
    }
    String::from_utf8_lossy(&kept).into_owned()
}

fn last_line(text: &str) -> Option<&str> {
    text.lines().rfind(|line| !line.trim().is_empty())
}

/// Why Claude Code ended without a result, as far as it said so.
fn crash_text(
    secret: &Secret,
    stderr: &str,
    unreadable: &str,
    status: Option<ExitStatus>,
) -> String {
    // Before a line is taken, because half of a secret would not be recognised.
    let (stderr, unreadable) = (secret.hide_in(stderr), secret.hide_in(unreadable));
    last_line(&stderr)
        .or_else(|| last_line(&unreadable))
        .map_or_else(
            || {
                let status = status.map_or_else(String::new, |status| format!(" ({status})"));
                format!("Claude Code ended without a result{status}")
            },
            str::to_owned,
        )
}

#[cfg(test)]
mod tests {
    use std::pin::pin;

    use futures_util::poll;
    use tokio::process::Command;

    use super::*;

    /// The end of the processes can take a while, and no command may start in it.
    #[tokio::test]
    async fn the_tools_end_before_the_processes() {
        let mut command = Command::new("sleep");
        command
            .arg("1000")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut sandbox = sandbox::start(command).unwrap();
        let over = CancellationToken::new();
        let mut run = Run {
            stdout: BufReader::new(sandbox.stdout.take().unwrap()),
            stderr: tokio::spawn(last_part(sandbox.stderr.take().unwrap())),
            sandbox,
            _helpers: JoinSet::new(),
            model: None,
            resumes: false,
            over: over.clone(),
            answer: None,
            unreadable: String::new(),
            session_missing: false,
        };

        let mut end = pin!(run.end());

        assert!(poll!(&mut end).is_pending());
        assert!(over.is_cancelled());
        let (status, _) = end.await;
        assert!(status.is_some_and(|status| !status.success()));
    }

    #[test]
    fn a_secret_over_two_lines_is_hidden_before_a_line_is_taken() {
        // Such a token is refused. This is the second protection.
        let secret = Secret::SubscriptionToken("first\nsecond".to_owned());
        let output = "Bad token first\nsecond\n";

        assert_eq!(crash_text(&secret, output, "", None), "Bad token [hidden]");
        assert_eq!(crash_text(&secret, "", output, None), "Bad token [hidden]");
    }
}
