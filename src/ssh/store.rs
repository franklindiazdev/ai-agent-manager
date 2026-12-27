//! The keys of the agents and their lists of servers, in the tables `ssh_keys` and
//! `ssh_servers`.

use anyhow::Context;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use ssh_key::PublicKey;

use crate::access::{self, Access, Internet};
use crate::api::App;
use crate::db::empty_wal;
use crate::events::Event;
use crate::section;

use super::{Blobs, Grant, Key, Login, Server, SshError, Stored};

const MAX_SERVERS: i64 = 50;
/// The time now, as it is stored.
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%SZ', 'now')";

/// The key of an agent and its servers, in the order in which they were added.
pub async fn stored(app: &App, agent_id: &str) -> anyhow::Result<Stored> {
    let agent_id = agent_id.to_owned();
    app.db
        .call(move |c| {
            section::agent_state(c, &agent_id)?.ok_or(SshError::NoAgent)?;
            Ok(Stored {
                key: load_key(c, &agent_id)?,
                servers: load_servers(c, &agent_id)?,
            })
        })
        .await
}

/// What a command of the agent gets: its key, for those of its servers that it reaches.
///
/// None without a key, without Commands, for an archived agent and for one that is not
/// there. Also without internet: the key would then only help somebody else, such as
/// another agent that shares a folder.
pub async fn grant(app: &App, agent_id: &str) -> anyhow::Result<Option<Grant>> {
    let agent_id = agent_id.to_owned();
    app.db
        .call(move |c| {
            // First, because most agents have none. The rest is only read for one.
            let Some(key) = load_key(c, &agent_id)? else {
                return Ok(None);
            };
            let is_active = section::agent_state(c, &agent_id)?.as_deref() == Some("active");
            let may_use = |access: &Access| access.commands && access.internet != Internet::None;
            let access = access::stored(c, &agent_id)?.filter(may_use);
            let (true, Some(access)) = (is_active, access) else {
                return Ok(None);
            };
            let mut servers = load_servers(c, &agent_id)?;
            servers.retain(|server| access.reaches(&server.login.host, server.login.port));
            Ok(Some(Grant { key, servers }))
        })
        .await
}

pub async fn save_key(app: &App, agent_id: &str, key: Key) -> anyhow::Result<()> {
    let public = key.public.to_openssh()?;
    change(app, agent_id, move |transaction, agent_id| {
        check_active(transaction, agent_id)?;
        if has_key(transaction, agent_id)? {
            return Err(SshError::HasKey.into());
        }
        transaction.execute(
            &format!(
                "INSERT INTO ssh_keys (agent_id, public_key, tpm_public, tpm_private, made_at)
                 VALUES (?1, ?2, ?3, ?4, {NOW})"
            ),
            params![agent_id, public, key.blobs.public, key.blobs.private],
        )?;
        Ok(())
    })
    .await
}

/// Deletes the key and its servers. They are then not in the files of the database either.
pub async fn delete_key(app: &App, agent_id: &str) -> anyhow::Result<()> {
    let (own, agent_id) = (app.clone(), agent_id.to_owned());
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            check_there(&transaction, &agent_id)?;
            let sql = "DELETE FROM ssh_keys WHERE agent_id = ?1";
            if transaction.execute(sql, [&agent_id])? == 0 {
                return Err(SshError::NoKey.into());
            }
            transaction.commit()?;
            own.events.send(Event::AgentChanged { agent_id });
            empty_wal(c, "an SSH key");
            Ok(())
        })
        .await
}

pub async fn save_server(
    app: &App,
    agent_id: &str,
    login: Login,
    host_keys: Vec<PublicKey>,
) -> anyhow::Result<()> {
    let host_keys = as_json(&host_keys)?;
    change(app, agent_id, move |transaction, agent_id| {
        check_active(transaction, agent_id)?;
        check_new_server(transaction, agent_id, &login)?;
        transaction.execute(
            &format!(
                "INSERT INTO ssh_servers
                     (id, agent_id, user, host, port, host_keys, looked_up_at)
                 VALUES (lower(hex(randomblob(16))), ?1, ?2, ?3, ?4, ?5, {NOW})"
            ),
            params![agent_id, login.user, login.host, login.port, host_keys],
        )?;
        Ok(())
    })
    .await
}

/// The name of an agent that may get a key now. It is asked before the TPM, and
/// `save_key` checks again.
pub(super) async fn name_for_new_key(app: &App, agent_id: &str) -> anyhow::Result<String> {
    let agent_id = agent_id.to_owned();
    app.db
        .call(move |c| {
            check_active(c, &agent_id)?;
            if has_key(c, &agent_id)? {
                return Err(SshError::HasKey.into());
            }
            let sql = "SELECT name FROM agents WHERE id = ?1";
            Ok(c.query_row(sql, [&agent_id], |row| row.get(0))?)
        })
        .await
}

/// Refuses a login that cannot be added now. It is asked before the server is, and
/// `save_server` checks again.
pub(super) async fn may_add_server(app: &App, agent_id: &str, login: &Login) -> anyhow::Result<()> {
    let (agent_id, login) = (agent_id.to_owned(), login.clone());
    app.db
        .call(move |c| check_new_server(c, &agent_id, &login))
        .await
}

/// The login of a server whose keys may be replaced now.
pub(super) async fn login_to_look_up(
    app: &App,
    agent_id: &str,
    server_id: &str,
) -> anyhow::Result<Login> {
    let (agent_id, server_id) = (agent_id.to_owned(), server_id.to_owned());
    app.db
        .call(move |c| {
            check_active(c, &agent_id)?;
            let mut servers = load_servers(c, &agent_id)?.into_iter();
            let server = servers.find(|server| server.id == server_id);
            Ok(server.ok_or(SshError::NoServer)?.login)
        })
        .await
}

/// Takes the keys that the server has now.
pub async fn replace_host_keys(
    app: &App,
    agent_id: &str,
    server_id: &str,
    host_keys: Vec<PublicKey>,
) -> anyhow::Result<()> {
    let host_keys = as_json(&host_keys)?;
    let server_id = server_id.to_owned();
    change(app, agent_id, move |transaction, agent_id| {
        check_active(transaction, agent_id)?;
        let sql = format!(
            "UPDATE ssh_servers SET host_keys = ?1, looked_up_at = {NOW}
             WHERE id = ?2 AND agent_id = ?3"
        );
        if transaction.execute(&sql, params![host_keys, server_id, agent_id])? == 0 {
            return Err(SshError::NoServer.into());
        }
        Ok(())
    })
    .await
}

pub async fn remove_server(app: &App, agent_id: &str, server_id: &str) -> anyhow::Result<()> {
    let server_id = server_id.to_owned();
    change(app, agent_id, move |transaction, agent_id| {
        check_there(transaction, agent_id)?;
        let sql = "DELETE FROM ssh_servers WHERE id = ?1 AND agent_id = ?2";
        if transaction.execute(sql, [&server_id, agent_id])? == 0 {
            return Err(SshError::NoServer.into());
        }
        Ok(())
    })
    .await
}

/// Makes a change for an agent, all of it or nothing, and tells the browsers. That is
/// done where the change is made, because the request may have been dropped by then.
async fn change(
    app: &App,
    agent_id: &str,
    make: impl FnOnce(&Transaction, &str) -> anyhow::Result<()> + Send + 'static,
) -> anyhow::Result<()> {
    let (own, agent_id) = (app.clone(), agent_id.to_owned());
    app.db
        .call(move |c| {
            let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            make(&transaction, &agent_id)?;
            transaction.commit()?;
            own.events.send(Event::AgentChanged { agent_id });
            Ok(())
        })
        .await
}

fn check_there(c: &Connection, agent_id: &str) -> anyhow::Result<()> {
    section::agent_state(c, agent_id)?.ok_or(SshError::NoAgent)?;
    Ok(())
}

/// An archived agent can only lose what it has.
fn check_active(c: &Connection, agent_id: &str) -> anyhow::Result<()> {
    match section::agent_state(c, agent_id)?.as_deref() {
        None => Err(SshError::NoAgent.into()),
        Some("archived") => Err(SshError::Archived.into()),
        Some(_) => Ok(()),
    }
}

fn check_new_server(c: &Connection, agent_id: &str, login: &Login) -> anyhow::Result<()> {
    check_active(c, agent_id)?;
    if !has_key(c, agent_id)? {
        return Err(SshError::NoKey.into());
    }
    let listed = "SELECT 1 FROM ssh_servers
                  WHERE agent_id = ?1 AND user = ?2 AND host = ?3 AND port = ?4";
    let same = params![agent_id, login.user, login.host, login.port];
    if c.prepare(listed)?.exists(same)? {
        return Err(SshError::Listed(login.clone()).into());
    }
    let count = "SELECT count(*) FROM ssh_servers WHERE agent_id = ?1";
    let count: i64 = c.query_row(count, [agent_id], |row| row.get(0))?;
    if count >= MAX_SERVERS {
        return Err(SshError::TooMany.into());
    }
    Ok(())
}

fn has_key(c: &Connection, agent_id: &str) -> rusqlite::Result<bool> {
    let sql = "SELECT 1 FROM ssh_keys WHERE agent_id = ?1";
    c.prepare(sql)?.exists([agent_id])
}

fn load_key(c: &Connection, agent_id: &str) -> anyhow::Result<Option<Key>> {
    let sql = "SELECT public_key, tpm_public, tpm_private FROM ssh_keys WHERE agent_id = ?1";
    let row = c.query_row(sql, [agent_id], |row| {
        let blobs = Blobs {
            public: row.get(1)?,
            private: row.get(2)?,
        };
        Ok((row.get::<_, String>(0)?, blobs))
    });
    let Some((public, blobs)) = row.optional()? else {
        return Ok(None);
    };
    let public = read_key(&public)?;
    Ok(Some(Key { public, blobs }))
}

fn load_servers(c: &Connection, agent_id: &str) -> anyhow::Result<Vec<Server>> {
    let mut statement = c.prepare(
        "SELECT id, user, host, port, host_keys FROM ssh_servers
         WHERE agent_id = ?1 ORDER BY rowid",
    )?;
    let rows = statement.query_map([agent_id], |row| {
        let login = Login {
            user: row.get(1)?,
            host: row.get(2)?,
            port: row.get(3)?,
        };
        Ok((row.get::<_, String>(0)?, login, row.get::<_, String>(4)?))
    })?;
    rows.map(|row| {
        let (id, login, host_keys) = row?;
        let lines: Vec<String> = serde_json::from_str(&host_keys)?;
        let host_keys = lines.iter().map(|line| read_key(line));
        Ok(Server {
            id,
            login,
            host_keys: host_keys.collect::<anyhow::Result<_>>()?,
        })
    })
    .collect()
}

/// The keys of a server as they are stored: lines of OpenSSH without their comments.
fn as_json(keys: &[PublicKey]) -> anyhow::Result<String> {
    let lines = keys
        .iter()
        .map(|key| PublicKey::from(key.key_data().clone()).to_openssh());
    let lines = lines.collect::<Result<Vec<_>, _>>()?;
    Ok(serde_json::to_string(&lines)?)
}

fn read_key(line: &str) -> anyhow::Result<PublicKey> {
    PublicKey::from_openssh(line).context("a stored SSH key cannot be read")
}
