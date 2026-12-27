//! Connects the SSH agent of a command with the database and the TPM.

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use ssh_key::Signature;
use tokio::task::spawn_blocking;

use crate::api::App;

use super::{Agent, Grant, Keeper, grant, tpm};

/// The SSH agent for a command that is about to start. None if the agent may not use a key
/// now.
pub async fn for_command(app: &App, agent_id: &str) -> anyhow::Result<Option<Agent>> {
    let grant = grant(app, agent_id).await?;
    Ok(grant.map(|grant| {
        let keeper = AppKeeper {
            app: app.clone(),
            agent_id: agent_id.to_owned(),
        };
        Agent::new(keeper, &grant.servers)
    }))
}

struct AppKeeper {
    app: App,
    agent_id: String,
}

impl Keeper for AppKeeper {
    /// Read anew each time, so that what the operator takes away counts at once, also for a
    /// command that is running.
    fn grant(&self) -> BoxFuture<'_, anyhow::Result<Option<Grant>>> {
        grant(&self.app, &self.agent_id).boxed()
    }

    fn sign<'a>(
        &'a self,
        grant: &'a Grant,
        data: &'a [u8],
    ) -> BoxFuture<'a, Result<Signature, String>> {
        let (config, blobs) = (self.app.config.clone(), grant.key.blobs.clone());
        let data = data.to_vec();
        // The TPM can be busy with the keys of others.
        let signing = spawn_blocking(move || tpm::sign(&config.tpm, &blobs, &data));
        async {
            match signing.await {
                Ok(signed) => signed.map_err(|problem| problem.to_string()),
                // The log has the reason.
                Err(_) => Err("The app failed to use the TPM.".to_owned()),
            }
        }
        .boxed()
    }
}
