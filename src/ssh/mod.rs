//! The key with which an agent logs in over SSH, and the servers where it may use it.

mod agent;
pub(crate) mod api;
pub mod keeper;
pub mod lookup;
mod serve;
mod server;
mod store;
pub mod tpm;

use std::fmt;

use ssh_key::PublicKey;
use tokio::task::spawn_blocking;

use crate::api::App;
use crate::sandbox::Gate;

pub use serve::{Agent, Keeper, MAX_USES, Use, serve_agent};
pub use server::{Login, Server, known_hosts, shown};
pub use store::{
    delete_key, grant, remove_server, replace_host_keys, save_key, save_server, stored,
};

/// The two parts of a key that the TPM gave out: `TPM2B_PUBLIC` and `TPM2B_PRIVATE`, with
/// their sizes.
#[derive(Clone, Debug, PartialEq)]
pub struct Blobs {
    pub public: Vec<u8>,
    pub private: Vec<u8>,
}

/// The key of an agent.
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub public: PublicKey,
    pub blobs: Blobs,
}

/// What the database has for an agent.
#[derive(Debug)]
pub struct Stored {
    pub key: Option<Key>,
    pub servers: Vec<Server>,
}

/// What a command of an agent gets.
#[derive(Clone)]
pub struct Grant {
    pub key: Key,
    /// Only those that the agent reaches with its Internet setting.
    pub servers: Vec<Server>,
}

/// Why something about SSH is refused. It travels inside `anyhow::Error`.
#[derive(Debug)]
pub enum SshError {
    NoAgent,
    Archived,
    NoKey,
    HasKey,
    NoServer,
    /// The login is in the list already.
    Listed(Login),
    TooMany,
    Invalid(String),
    NoTpm(String),
    NoHostKey(String),
}

impl SshError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoAgent | Self::NoServer => "not_found",
            Self::Archived => "archived",
            Self::NoKey => "no_key",
            Self::HasKey => "has_key",
            Self::Listed(_) => "server_listed",
            Self::TooMany => "too_many_servers",
            Self::Invalid(_) => "invalid_server",
            Self::NoTpm(_) => "no_tpm",
            Self::NoHostKey(_) => "no_host_key",
        }
    }
}

impl fmt::Display for SshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoAgent => "This agent is not there.",
            Self::Archived => "This agent is archived. Restore it first.",
            Self::NoKey => "This agent has no key. Make one first.",
            Self::HasKey => "This agent has a key already.",
            Self::NoServer => "This server is not in the list any more.",
            Self::Listed(login) => return write!(f, "{login} is in the list already."),
            Self::TooMany => "An agent can have at most 50 servers.",
            Self::Invalid(problem) | Self::NoTpm(problem) | Self::NoHostKey(problem) => problem,
        })
    }
}

impl std::error::Error for SshError {}

/// Makes a key for an agent in the TPM.
pub async fn make_key(app: &App, agent_id: &str) -> anyhow::Result<()> {
    let name = store::name_for_new_key(app, agent_id).await?;
    let device = app.config.tpm.clone();
    let made = spawn_blocking(move || tpm::make_key(&device)).await?;
    let (public, blobs) = made.map_err(|error| SshError::NoTpm(error.to_string()))?;
    // The line for `authorized_keys` has to stay one line.
    let comment = format!("{}@ai-agent-manager", name.replace(char::is_control, " "));
    let public = PublicKey::new(public, comment);
    save_key(app, agent_id, Key { public, blobs }).await
}

/// Adds a login with the keys that its server has now.
///
/// `gate` is `Gate::new(Reach::Public, allowed_hosts)`. Only tests have another one.
pub async fn add_server(app: &App, agent_id: &str, text: &str, gate: &Gate) -> anyhow::Result<()> {
    let login = Login::parse(text)?;
    store::may_add_server(app, agent_id, &login).await?;
    let host_keys = lookup::host_keys(&login, gate).await?;
    save_server(app, agent_id, login, host_keys).await
}

/// Replaces the host keys of a server with the ones that it has now. `gate` is as for
/// `add_server`.
pub async fn look_up_again(
    app: &App,
    agent_id: &str,
    server_id: &str,
    gate: &Gate,
) -> anyhow::Result<()> {
    let login = store::login_to_look_up(app, agent_id, server_id).await?;
    let host_keys = lookup::host_keys(&login, gate).await?;
    replace_host_keys(app, agent_id, server_id, host_keys).await
}
