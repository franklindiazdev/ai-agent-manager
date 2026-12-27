//! Deletes an agent with all that the app keeps about it.
//!
//! The database changes in one step, which also notes the id in `removed_agents`. The folder
//! of the agent, which can be large, goes after that. If the app is stopped in between, the
//! next start finishes it.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::Path;

use rusqlite::TransactionBehavior;
use tokio::sync::Mutex;
use tokio::task::spawn_blocking;

use super::store::{AgentError, file_path, find, io_error, run};
use crate::api::App;
use crate::commands;
use crate::db::empty_wal;
use crate::events::Event;
use crate::{files, run_folder};

/// Takes the agent `?1` out of every table, first what refers to something else. What it
/// added to General stays, with its name.
const CHANGES: [&str; 13] = [
    "DELETE FROM steps WHERE message_id IN (
         SELECT messages.id FROM messages
         JOIN conversations ON conversations.id = conversation_id WHERE agent_id = ?1)",
    "DELETE FROM messages WHERE conversation_id IN (
         SELECT id FROM conversations WHERE agent_id = ?1)",
    "DELETE FROM conversations WHERE agent_id = ?1",
    "DELETE FROM tool_receipts WHERE agent_id = ?1",
    "DELETE FROM notes WHERE agent_id = ?1",
    "UPDATE notes SET author_id = NULL,
                      deleted_author = (SELECT name FROM agents WHERE id = ?1)
     WHERE author_id = ?1",
    "INSERT INTO removed_contents SELECT content_id FROM files WHERE agent_id = ?1",
    "DELETE FROM files WHERE agent_id = ?1",
    "UPDATE files SET author_id = NULL,
                      deleted_author = (SELECT name FROM agents WHERE id = ?1)
     WHERE author_id = ?1",
    // Its servers go with it.
    "DELETE FROM ssh_keys WHERE agent_id = ?1",
    "DELETE FROM access WHERE agent_id = ?1",
    "INSERT INTO removed_agents (id) VALUES (?1)",
    "DELETE FROM agents WHERE id = ?1",
];

/// Held while folders are removed. Two that remove the same one are in each other's way.
static REMOVING: Mutex<()> = Mutex::const_new(());

/// Deletes an archived agent. Its file in the agents folder goes only `with_file`, because
/// Claude Code uses it too. Its working folder and other folders stay in any case.
pub async fn delete(app: &App, id: &str, with_file: bool) -> Result<(), AgentError> {
    let (own, id) = (app.clone(), id.to_owned());
    let folder = run(app, move |c, dir| {
        let transaction = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let agent = find(&transaction, &id)?;
        if agent.state != "archived" {
            return Err(AgentError::NotArchived);
        }
        // It begins nothing any more. From here to the end, nobody can restore it, because
        // nobody else has the database.
        if own.chats.has_reply_of(&id) || commands::is_home_in_use(&own.config, &id)? {
            return Err(AgentError::Busy);
        }
        for change in CHANGES {
            transaction.execute(change, [&id])?;
        }
        // Last, so that the operator can try again if it fails.
        if with_file {
            let path = file_path(dir, &agent.name);
            match fs::remove_file(&path) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(io_error(&path, error));
                }
                _ => {}
            }
        }
        transaction.commit()?;
        // All of this here, because the request may have been dropped by now.
        own.events.send(Event::AgentChanged { agent_id: id });
        // They show its name in another way now.
        own.events.send(Event::NoteChanged { agent_id: None });
        own.events.send(Event::FileChanged { agent_id: None });
        files::remove_noted(&own, c);
        empty_wal(c, "an agent");
        Ok(tokio::spawn(async move { finish(&own).await }))
    })
    .await?;
    // It is deleted in any case. What does not work now is done at the next start.
    if let Err(error) = folder.await.map_err(anyhow::Error::from).flatten() {
        eprintln!("cannot remove the folder of a deleted agent: {error:#}");
    }
    Ok(())
}

/// Removes the folders of deleted agents, with their programs and what Claude Code kept. What
/// cannot be removed goes to the log and stays noted, and the others go all the same.
pub async fn finish(app: &App) -> anyhow::Result<()> {
    let _alone = REMOVING.lock().await;
    let noted = app.db.call(|c| {
        let mut noted = c.prepare("SELECT id FROM removed_agents")?;
        let ids = noted.query_map([], |row| row.get(0))?;
        let ids = ids.collect::<Result<Vec<String>, _>>()?;
        if !ids.is_empty() {
            // The app may have been stopped before this.
            empty_wal(c, "an agent");
        }
        Ok(ids)
    });
    for id in noted.await? {
        let folder = app.config.agent_dir(&id);
        // Not where the database is used, because it can have many files.
        let removed = spawn_blocking(move || {
            remove_for_good(&folder)
                .inspect_err(|error| eprintln!("cannot remove {}: {error}", folder.display()))
        });
        if removed.await?.is_ok() {
            let forget = "DELETE FROM removed_agents WHERE id = ?1";
            app.db.call(move |c| Ok(c.execute(forget, [id])?)).await?;
        }
    }
    Ok(())
}

/// Also after a power cut, because nothing would remove it once its note is gone.
fn remove_for_good(folder: &Path) -> io::Result<()> {
    run_folder::remove(folder)?;
    match folder.parent().map(File::open) {
        Some(Ok(agents)) => agents.sync_all(),
        Some(Err(error)) if error.kind() != ErrorKind::NotFound => Err(error),
        // No agent has a folder yet.
        _ => Ok(()),
    }
}
