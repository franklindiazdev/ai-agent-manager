use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, Permissions, TryLockError};
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::net::Shutdown;
use std::os::fd::RawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use ai_agent_manager::agents;
use ai_agent_manager::api::{App, router};
use ai_agent_manager::auth;
use ai_agent_manager::chat::{self, Chats};
use ai_agent_manager::commands::{self, Browsers, NoCommands};
use ai_agent_manager::config::Config;
use ai_agent_manager::db::{BACKUPS, Db};
use ai_agent_manager::documents;
use ai_agent_manager::events::Events;
use ai_agent_manager::files::{self, View};
use ai_agent_manager::pages;
use ai_agent_manager::run_folder;
use ai_agent_manager::sandbox::{self, BROKEN_TOKEN, Gate, Secret};
use ai_agent_manager::tools::Queues;
use anyhow::{Context, bail, ensure};
use tokio::net::TcpListener;

mod service;
mod terminal;

const PASSWORD_PROMPT: &str = "Password: ";
const TOKEN_PROMPT: &str =
    "Claude token (create one with `claude setup-token`, leave empty to add later): ";

fn main() -> anyhow::Result<()> {
    // Every file the program creates is private, including SQLite's WAL files.
    // SAFETY: umask only changes the process file mode mask and cannot fail.
    unsafe { libc::umask(0o077) };

    let mut args = std::env::args_os().skip(1);
    let command = args.next();
    let command = command.as_deref().and_then(|command| command.to_str());
    let argument = args.next();
    // Only copies bytes, so it needs neither a runtime nor the configuration.
    if let (Some("mcp"), Some(socket)) = (command, &argument) {
        return bridge(Path::new(socket));
    }
    // Internal: starts Bubblewrap, see `sandbox::start`.
    if let (Some("sandbox-watch"), Some(argument)) = (command, &argument) {
        end_with(match argument.to_str() {
            Some("--in-scope") => {
                let mark = number(args.next())?;
                let bubblewrap = args.next().context("no Bubblewrap to run")?;
                sandbox::watch::run_in_scope(mark, &bubblewrap, args)
            }
            _ => sandbox::watch::run(argument, args),
        });
    }
    // Internal: the first program in the sandbox of a command, see `commands::run`.
    if let (Some("sandbox-init"), Some("run")) =
        (command, argument.as_ref().and_then(|a| a.to_str()))
    {
        // With only one thread, because threads count as processes there.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let mark = number(args.next())?;
        end_with(runtime.block_on(sandbox::inside::run_command(mark)));
    }
    // Internal: how SSH gets out of that sandbox.
    if let (Some("connect"), Some(host)) = (command, &argument) {
        let port = args.next().context("no port to connect to")?;
        let connected = sandbox::inside::connect(&host.to_string_lossy(), &port.to_string_lossy());
        end_with(connected.and_then(relay).map(|()| 0));
    }
    // Internal: reads a page of the web in a sandbox, see `pages`.
    if let (Some("page-read"), Some(file)) = (command, &argument) {
        end_with(read_page(Path::new(file)));
    }
    // Internal: turns a document into text in a sandbox, see `documents`.
    if let (Some("document-read"), Some(file)) = (command, &argument) {
        end_with(read_document(Path::new(file)));
    }

    let runtime = tokio::runtime::Runtime::new()?;
    match command {
        Some("init") => runtime.block_on(init()),
        Some("serve") => runtime.block_on(serve()),
        Some("install-service") => service::install(),
        // Internal: the first program in a sandbox, see `sandbox::command`.
        Some("sandbox-init") if argument.is_some_and(|argument| argument == "--") => {
            let program = args.next().context("no program to run")?;
            end_with(runtime.block_on(sandbox::inside::run(program, args)))
        }
        _ => bail!("usage: ai-agent-manager init|serve|install-service|mcp <socket>"),
    }
}

/// Passes on the exit code of a program. An error goes on one line, because the
/// app reads it.
fn end_with(code: anyhow::Result<i32>) -> ! {
    std::process::exit(code.unwrap_or_else(|error| {
        eprintln!("{error:#}");
        1
    }))
}

/// The number of a file that the app has opened for this process.
fn number(argument: Option<OsString>) -> anyhow::Result<RawFd> {
    let number = argument
        .as_ref()
        .and_then(|number| number.to_str()?.parse().ok());
    number.context("this command is only for the app itself")
}

/// Prints the page that `file` asks for.
fn read_page(file: &Path) -> anyhow::Result<i32> {
    let answer = pages::run(file)?;
    io::stdout().write_all(answer.as_bytes())?;
    Ok(0)
}

/// Prints the text of the document that `file` asks for.
fn read_document(file: &Path) -> anyhow::Result<i32> {
    let text = documents::run(file)?;
    io::stdout().write_all(&text)?;
    Ok(0)
}

/// Connects stdin and stdout to the tool socket, until either side ends.
fn bridge(socket: &Path) -> anyhow::Result<()> {
    let server = UnixStream::connect(socket);
    relay(server.with_context(|| format!("cannot connect to {}", socket.display()))?)
}

/// Copies stdin to a server and its answers to stdout, until either side ends.
fn relay(mut from_server: UnixStream) -> anyhow::Result<()> {
    let mut to_server = from_server.try_clone()?;
    thread::spawn(move || {
        // A failure ends the input too, and the server then closes.
        let _ = copy(&mut io::stdin().lock(), &mut to_server);
        let _ = to_server.shutdown(Shutdown::Write);
    });
    Ok(copy(&mut from_server, &mut io::stdout().lock())?)
}

/// Unlike `io::copy`, it never leaves this to the kernel. That would keep the pipe of
/// Claude Code locked while the server does not read. Then Claude Code would hang in its
/// next write, and read no answer, for which the server may be waiting.
fn copy(from: &mut impl Read, to: &mut impl Write) -> io::Result<()> {
    let mut buffer = [0; 8192];
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        to.write_all(&buffer[..read])?;
        to.flush()?;
    }
}

/// Sets the password and the Claude token. Safe to run again.
async fn init() -> anyhow::Result<()> {
    let config = Config::load()?;
    let data_dir = &config.data_dir;
    let database = data_dir.join("manager.db");
    // An older app that is running does not know the changed database. Held to the
    // end, so that none starts meanwhile. Otherwise both can use it at the same time.
    let _lock = if Db::needs_change(&database)? {
        let running = "AI Agent Manager is running. Stop it first, because this version has to \
                       change the database.";
        Some(lock(data_dir)?.context(running)?)
    } else {
        None
    };

    let password = read_secret(PASSWORD_PROMPT)?;
    auth::check_password(&password)?;
    let token = read_token()?;
    // Before anything is changed. Otherwise only the first reply would tell.
    Secret::parse(&token)?;

    fs::create_dir_all(data_dir)
        .with_context(|| format!("cannot create {}", data_dir.display()))?;
    set_mode(data_dir, 0o700)?;

    let db = Db::open(&database)?;
    set_mode(&database, 0o600)?;
    auth::set_password(&db, &password).await?;

    let token = token.trim();
    if !token.is_empty() {
        write_private(&config.claude_token_file(), token)?;
    }

    println!("Ready. Data is in {}", data_dir.display());
    Ok(())
}

/// Serves the web interface on this computer until stopped.
async fn serve() -> anyhow::Result<()> {
    let mut config = Config::load()?;

    let database = config.data_dir.join("manager.db");
    let not_set_up = "not set up yet: run `ai-agent-manager init` first";
    // Checked first, because opening would create an empty database.
    ensure!(database.is_file(), not_set_up);
    // Before the database is opened, because that may already change it.
    let _lock = lock(&config.data_dir)?.with_context(|| {
        let data_dir = config.data_dir.display();
        format!("AI Agent Manager is already running with the data folder {data_dir}")
    })?;
    let db = Db::open(&database)?;
    ensure!(auth::has_password(&db).await?, not_set_up);
    sandbox::check(&config.self_bin).await?;

    let listener = TcpListener::bind(("127.0.0.1", config.port))
        .await
        .with_context(|| format!("cannot listen on port {}", config.port))?;
    // Port 0 asks the system for a free one, and the Host check needs to know it.
    config.port = listener.local_addr()?.port();
    // Not fatal: a folder that stays behind does no harm. Nothing else runs yet
    // that this could keep waiting.
    if let Err(error) = run_folder::remove_leftovers(&config) {
        eprintln!("cannot remove what an earlier run left: {error:#}");
    }
    // Not before the port is taken, because a copy that is running has it.
    chat::end_interrupted(&db).await?;
    // Not fatal: agents can still talk and keep notes.
    let no_commands = match commands::check(&config).await {
        Ok(()) => NoCommands::default(),
        Err(reason) => {
            eprintln!("{reason}");
            NoCommands::because(reason)
        }
    };

    // Not waited for, because a name service can take long to answer.
    tokio::spawn(Gate::learn_closed(config.allowed_hosts.clone()));
    tokio::spawn(back_up_daily(db.clone(), config.data_dir.join(BACKUPS)));
    let started = format!(
        "Listening on http://127.0.0.1:{}\npages in a browser: {}\n",
        config.port,
        Browsers::find(&config)
    );
    // Written at once, because who started this may only wait for the first line.
    print!("{started}");
    let app = App {
        config: Arc::new(config),
        db,
        events: Events::default(),
        chats: Chats::default(),
        queues: Queues::default(),
        no_commands,
    };
    // Not fatal: every other file is there. Nothing saves one yet that this could disturb.
    if let Err(error) = files::clean_up(&app).await {
        eprintln!("cannot finish what an earlier run did with files: {error:#}");
    }
    if let Err(error) = View::remove_leftovers(&app.config) {
        eprintln!("cannot remove what earlier commands had of files: {error:#}");
    }
    // Not waited for, because it can be large, and nothing uses it.
    let deleting = app.clone();
    tokio::spawn(async move {
        if let Err(error) = agents::delete::finish(&deleting).await {
            eprintln!("cannot finish the deletion of an agent: {error:#}");
        }
    });
    tokio::spawn(commands::check_again(app.clone(), async |config| {
        commands::check(&config).await
    }));
    axum::serve(listener, router(app)).await?;
    Ok(())
}

/// Keeps a second copy away from the data folder for as long as the file is open.
/// The system closes it with the process, however that ends, and programs that
/// the app starts do not get it. Nothing if another copy has it.
fn lock(data_dir: &Path) -> anyhow::Result<Option<File>> {
    let path = data_dir.join("manager.lock");
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("cannot lock {}", path.display()))
        }
    }
}

/// Looks every hour, so a new day gets its copy soon after it starts.
async fn back_up_daily(db: Db, dir: PathBuf) {
    let mut hourly = tokio::time::interval(Duration::from_secs(60 * 60));
    loop {
        hourly.tick().await;
        if let Err(error) = db.daily_backup(&dir).await {
            eprintln!("cannot back up the database: {error:#}");
        }
    }
}

/// Asks without echo on a terminal. Otherwise reads one line from stdin, where
/// the end of input counts as an empty line.
fn read_secret(prompt: &str) -> anyhow::Result<String> {
    if io::stdin().is_terminal() {
        return Ok(rpassword::prompt_password(prompt)?);
    }
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}

/// Takes everything that comes, from a terminal or a pipe, so that a token that
/// was broken over two lines is refused and not shortened.
fn read_token() -> anyhow::Result<String> {
    if io::stdin().is_terminal() {
        return terminal::ask_for_one_line(TOKEN_PROMPT)?
            .with_context(|| format!("{BROKEN_TOKEN}: paste it as one line"));
    }
    let mut token = String::new();
    io::stdin().lock().read_to_string(&mut token)?;
    Ok(token)
}

fn set_mode(path: &Path, mode: u32) -> anyhow::Result<()> {
    fs::set_permissions(path, Permissions::from_mode(mode))
        .with_context(|| format!("cannot set permissions on {}", path.display()))
}

/// Replaces `path` in one step, so a reader never sees half a secret.
fn write_private(path: &Path, content: &str) -> anyhow::Result<()> {
    let temporary = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    // An earlier, interrupted run may have left the file with other permissions.
    file.set_permissions(Permissions::from_mode(0o600))?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    fs::rename(&temporary, path).with_context(|| format!("cannot write {}", path.display()))
}
