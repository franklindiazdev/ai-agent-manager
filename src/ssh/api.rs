//! The routes for the key of an agent and its servers. Each answers with all of it.
//!
//! No request says what key a server has: the host keys, which decide what the app signs,
//! only come from a look-up.

use std::net::IpAddr;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::{Login, SshError, shown};
use crate::access::{self, Access};
use crate::api::{ApiError, App, parsed_or};
use crate::sandbox::{Gate, Reach};

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/agents/{id}/ssh", get(get_ssh))
        .route(
            "/api/agents/{id}/ssh/key",
            post(make_key).delete(delete_key),
        )
        .route("/api/agents/{id}/ssh/servers", post(add_server))
        .route(
            "/api/agents/{id}/ssh/servers/{server}",
            delete(remove_server),
        )
        .route(
            "/api/agents/{id}/ssh/servers/{server}/look-up",
            post(look_up_again),
        )
}

/// What the operator sees. The parts of the key for the TPM are not in it.
#[derive(Serialize)]
struct Ssh {
    /// The line for `authorized_keys`.
    public_key: Option<String>,
    servers: Vec<Server>,
}

#[derive(Serialize)]
struct Server {
    id: String,
    login: String,
    host_keys: Vec<HostKey>,
    /// Why commands do not get there with the present setting of Internet.
    not_reached: Option<String>,
}

#[derive(Serialize)]
struct HostKey {
    kind: &'static str,
    fingerprint: String,
}

/// Refusals keep their code. Anything else is an unexpected failure.
fn ssh_error(error: anyhow::Error) -> ApiError {
    let Some(refusal) = error.downcast_ref::<SshError>() else {
        return error.into();
    };
    let status = match refusal {
        SshError::NoAgent | SshError::NoServer => StatusCode::NOT_FOUND,
        SshError::Archived
        | SshError::NoKey
        | SshError::HasKey
        | SshError::Listed(_)
        | SshError::TooMany
        | SshError::NoTpm(_) => StatusCode::CONFLICT,
        SshError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
        SshError::NoHostKey(_) => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, refusal.code(), refusal.to_string())
}

/// All that the agent has for SSH.
async fn all(app: &App, agent_id: &str) -> Result<Json<Ssh>, ApiError> {
    let stored = super::stored(app, agent_id).await.map_err(ssh_error)?;
    let access = access::get(app, agent_id).await?;
    let public_key = stored.key.map(|key| key.public.to_openssh());
    let public_key = public_key.transpose().map_err(anyhow::Error::from)?;
    let servers = stored.servers.into_iter().map(|server| Server {
        not_reached: not_reached(&server.login, &access),
        id: server.id,
        login: server.login.to_string(),
        host_keys: server
            .host_keys
            .iter()
            .map(|key| {
                let (kind, fingerprint) = shown(key.key_data());
                HostKey { kind, fingerprint }
            })
            .collect(),
    });
    Ok(Json(Ssh {
        public_key,
        servers: servers.collect(),
    }))
}

fn not_reached(login: &Login, access: &Access) -> Option<String> {
    let Login { host, port, .. } = login;
    if access.reaches(host, *port) {
        return None;
    }
    Some(match host.parse::<IpAddr>().is_ok() {
        true => "Not reachable: an address needs All public sites.".to_owned(),
        false => format!("Not reachable: Internet doesn't include {host}:{port}."),
    })
}

/// The way on which the app asks a server for its keys. Only to what commands could reach.
fn gate(app: &App) -> Gate {
    Gate::new(Reach::Public, app.config.allowed_hosts.clone())
}

async fn get_ssh(State(app): State<App>, Path(id): Path<String>) -> Result<Json<Ssh>, ApiError> {
    all(&app, &id).await
}

async fn make_key(State(app): State<App>, Path(id): Path<String>) -> Result<Json<Ssh>, ApiError> {
    super::make_key(&app, &id).await.map_err(ssh_error)?;
    all(&app, &id).await
}

async fn delete_key(State(app): State<App>, Path(id): Path<String>) -> Result<Json<Ssh>, ApiError> {
    super::delete_key(&app, &id).await.map_err(ssh_error)?;
    all(&app, &id).await
}

#[derive(Deserialize)]
struct NewServer {
    server: String,
}

async fn add_server(
    State(app): State<App>,
    Path(id): Path<String>,
    body: Result<Json<NewServer>, JsonRejection>,
) -> Result<Json<Ssh>, ApiError> {
    let new = parsed_or("invalid_server", body)?;
    let added = super::add_server(&app, &id, &new.server, &gate(&app)).await;
    added.map_err(ssh_error)?;
    all(&app, &id).await
}

async fn remove_server(
    State(app): State<App>,
    Path((id, server)): Path<(String, String)>,
) -> Result<Json<Ssh>, ApiError> {
    let removed = super::remove_server(&app, &id, &server).await;
    removed.map_err(ssh_error)?;
    all(&app, &id).await
}

async fn look_up_again(
    State(app): State<App>,
    Path((id, server)): Path<(String, String)>,
) -> Result<Json<Ssh>, ApiError> {
    let looked_up = super::look_up_again(&app, &id, &server, &gate(&app)).await;
    looked_up.map_err(ssh_error)?;
    all(&app, &id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Over the routes, only a server elsewhere could give this.
    #[test]
    fn a_server_without_a_key_is_a_bad_gateway() {
        let refusal = SshError::NoHostKey("No key.".to_owned());

        let error = ssh_error(refusal.into());

        assert_eq!(error.status, StatusCode::BAD_GATEWAY);
        assert_eq!((error.code, &*error.message), ("no_host_key", "No key."));
    }
}
