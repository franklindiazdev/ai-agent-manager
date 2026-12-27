//! Serves the SSH agent of a command on a socket, and remembers what its key was used for.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use ssh_key::Signature;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;
use tokio::time::sleep;

use super::agent::{
    Connection, EXTENSION_FAILURE, FAILURE, Request, SUCCESS, list_answer, sign_answer,
};
use super::{Grant, Server, known_hosts};

/// How many uses an agent remembers. With so many, some may be missing.
pub const MAX_USES: usize = 20;
const MAX_CONNECTIONS: usize = 4;
const MAX_MESSAGE_BYTES: u32 = 256 * 1024;
/// For all connections of a command together.
const MAX_REQUESTS: usize = 100;
/// The same for requests for the list. Each one reads the database.
const MAX_LISTS: usize = 1000;

/// Where the SSH agent of a command gets what it needs.
pub trait Keeper: Send + Sync + 'static {
    /// What holds at this moment. None if the agent may not use its key.
    fn grant(&self) -> BoxFuture<'_, anyhow::Result<Option<Grant>>>;
    /// An error is a sentence for the operator.
    fn sign<'a>(
        &'a self,
        grant: &'a Grant,
        data: &'a [u8],
    ) -> BoxFuture<'a, Result<Signature, String>>;
}

/// One login, or why there was none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Use {
    /// Such as `deploy@example.com`. None if no server from the list is known to be meant.
    pub login: Option<String>,
    pub refused: Option<String>,
}

impl Use {
    pub(super) fn refused(login: Option<String>, reason: impl Into<String>) -> Use {
        Use {
            login,
            refused: Some(reason.into()),
        }
    }
}

/// The SSH agent of one command.
pub struct Agent {
    keeper: Box<dyn Keeper>,
    known_hosts: String,
    /// None once the command is over.
    uses: Mutex<Option<Vec<Use>>>,
    requests: AtomicUsize,
    lists: AtomicUsize,
    has_logged: AtomicBool,
}

impl Agent {
    /// `servers` are those that the agent has now, for [`Agent::known_hosts`]. For each
    /// signature the keeper is asked again, before it and after it.
    pub fn new(keeper: impl Keeper, servers: &[Server]) -> Agent {
        Agent {
            keeper: Box::new(keeper),
            known_hosts: known_hosts(servers),
            uses: Mutex::new(Some(Vec::new())),
            requests: AtomicUsize::new(0),
            lists: AtomicUsize::new(0),
            has_logged: AtomicBool::new(false),
        }
    }

    /// The text for `ssh_known_hosts`.
    pub fn known_hosts(&self) -> &str {
        &self.known_hosts
    }

    /// What the command did with the key up to now, each thing once, at most
    /// [`MAX_USES`]. A login that worked is only missing if that many did.
    pub fn uses(&self) -> Vec<Use> {
        self.lock_uses().clone().unwrap_or_default()
    }

    /// For the end of the command. Returns the [`Agent::uses`] up to now. No signature is given
    /// out after this, also not for a request that has come already, so none is missing.
    pub fn close(&self) -> Vec<Use> {
        self.lock_uses().take().unwrap_or_default()
    }

    async fn answer(&self, connection: &mut Connection, message: &[u8]) -> Vec<u8> {
        let answer = match Request::parse(message) {
            Request::List => self.list().await,
            Request::Bind(fields) => match connection.bind(fields) {
                Ok(()) => Some(vec![SUCCESS]),
                Err(reason) => {
                    // Also if no request follows.
                    self.remember(Use::refused(None, reason));
                    None
                }
            },
            Request::Sign(fields) => match self.sign(connection, fields).await {
                Ok((login, answer)) => {
                    let worked = Use {
                        login: Some(login),
                        refused: None,
                    };
                    self.remember(worked).then_some(answer)
                }
                Err(refusal) => {
                    self.remember(refusal);
                    None
                }
            },
            Request::OtherExtension => Some(vec![EXTENSION_FAILURE]),
            Request::Other => None,
        };
        answer.unwrap_or_else(|| vec![FAILURE])
    }

    async fn list(&self) -> Option<Vec<u8>> {
        if self.lists.fetch_add(1, Ordering::Relaxed) >= MAX_LISTS {
            let reason = format!("more than {MAX_LISTS} list requests in one command");
            self.remember(Use::refused(None, reason));
            return None;
        }
        let grant = self.grant().await.ok()?;
        list_answer(grant.as_ref().map(|grant| &grant.key.public)).ok()
    }

    /// The login and the answer with the signature, or why there is none.
    async fn sign(&self, connection: &Connection, fields: &[u8]) -> Result<(String, Vec<u8>), Use> {
        if self.requests.fetch_add(1, Ordering::Relaxed) >= MAX_REQUESTS {
            let reason = format!("more than {MAX_REQUESTS} requests in one command");
            return Err(Use::refused(None, reason));
        }
        let unreadable = |reason| Use::refused(None, reason);
        let grant = self.grant().await.map_err(unreadable)?;
        let allowed = connection.check(fields, grant.as_ref())?;
        let signed = match self.keeper.sign(allowed.grant, allowed.data).await {
            Ok(signature) => sign_answer(&signature).map_err(|error| error.to_string()),
            Err(problem) => Err(problem),
        };
        let answer = signed.map_err(|problem| Use::refused(Some(allowed.login), problem))?;
        // That can have taken long, and the operator can have taken something away since.
        let grant = self.grant().await.map_err(unreadable)?;
        let allowed = connection.check(fields, grant.as_ref())?;
        Ok((allowed.login, answer))
    }

    /// What the keeper says now. The error is a reason to refuse.
    async fn grant(&self) -> Result<Option<Grant>, &'static str> {
        self.keeper.grant().await.map_err(|error| {
            // Once is enough. A command can ask as often as it likes, and must not fill the
            // disk with that.
            if !self.has_logged.swap(true, Ordering::Relaxed) {
                eprintln!("cannot read what an agent may do over SSH: {error:#}");
            }
            "the app could not read its list of servers"
        })
    }

    /// `false` once the command is over. Then nobody would learn of this, so it must not
    /// happen.
    fn remember(&self, new: Use) -> bool {
        let mut uses = self.lock_uses();
        uses.as_mut().map(|uses| add(uses, new)).is_some()
    }

    fn lock_uses(&self) -> MutexGuard<'_, Option<Vec<Use>>> {
        self.uses.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// See [`Agent::uses`].
fn add(uses: &mut Vec<Use>, new: Use) {
    if new.refused.is_some() {
        if !uses.contains(&new) && uses.len() < MAX_USES {
            uses.push(new);
        }
        return;
    }
    // It takes the place of what is known about the same login.
    let place = uses.iter().position(|known| known.login == new.login);
    uses.retain(|known| known.login != new.login);
    if let Some(place) = place {
        return uses.insert(place, new);
    }
    if uses.len() == MAX_USES {
        // Many refusals must not hide a login that worked.
        match uses.iter().rposition(|known| known.refused.is_some()) {
            Some(place) => uses.remove(place),
            None => return,
        };
    }
    uses.push(new);
}

/// Serves the command that has `listener` in its channel folder. Dropping this ends the
/// open connections too.
///
/// Connections over the limit wait until another one ends.
pub async fn serve_agent(listener: UnixListener, agent: Arc<Agent>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => match accepted {
                Ok((client, _)) => {
                    connections.spawn(serve(client, agent.clone()));
                }
                Err(error) => {
                    eprintln!("cannot accept a connection to an SSH agent: {error}");
                    // Such as too many open files, which does not pass at once.
                    sleep(Duration::from_secs(1)).await;
                }
            },
            Some(_) = connections.join_next() => {}
        }
    }
}

async fn serve(mut client: UnixStream, agent: Arc<Agent>) {
    let mut connection = Connection::Unbound;
    // Otherwise the client left, or sent a message that is too long.
    while let Ok(message) = read_message(&mut client).await {
        let answer = agent.answer(&mut connection, &message).await;
        if write_message(&mut client, &answer).await.is_err() {
            break;
        }
    }
}

async fn read_message(client: &mut UnixStream) -> io::Result<Vec<u8>> {
    let length = client.read_u32().await?;
    // Before there is any room for it.
    if length > MAX_MESSAGE_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut message = vec![0; length as usize];
    client.read_exact(&mut message).await?;
    Ok(message)
}

async fn write_message(client: &mut UnixStream, message: &[u8]) -> io::Result<()> {
    let length = u32::try_from(message.len()).map_err(io::Error::other)?;
    client.write_u32(length).await?;
    client.write_all(message).await
}
