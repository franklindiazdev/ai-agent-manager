//! The routes for files.

use std::io::Read;

use anyhow::Context;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::StatusCode;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS,
};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, put};
use axum::{Json, Router};
use serde::Deserialize;
use tokio::task::spawn_blocking;

use super::{FileError, MAX_SIZE, NewFile, StoredFile};
use crate::api::{ApiError, App, parsed_or};
use crate::section::{Section, Writer};

pub(crate) fn routes() -> Router<App> {
    let of_section = || {
        let limit = DefaultBodyLimit::max(MAX_SIZE);
        get(list_files).post(upload_file).layer(limit)
    };
    Router::new()
        .route("/api/agents/{id}/files", of_section())
        .route("/api/general/files", of_section())
        .route("/api/files/{id}", delete(delete_file))
        .route("/api/files/{id}/content", get(download_file))
        .route("/api/files/{id}/secret", put(set_secret))
}

/// Refusals keep their code. Anything else is an unexpected failure.
fn file_error(error: anyhow::Error) -> ApiError {
    let Some(refusal) = error.downcast_ref::<FileError>() else {
        return error.into();
    };
    let status = match refusal {
        FileError::NoFile | FileError::NoAgent => StatusCode::NOT_FOUND,
        FileError::Archived | FileError::NameTaken { .. } => StatusCode::CONFLICT,
        FileError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        FileError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
        // Only for agents, which do not come this way.
        FileError::GeneralOff
        | FileError::NotYours
        | FileError::Secret
        | FileError::NotText
        | FileError::TooMany => StatusCode::FORBIDDEN,
    };
    ApiError::new(status, refusal.code(), refusal.to_string())
}

async fn list_files(
    State(app): State<App>,
    section: Section,
) -> Result<Json<Vec<StoredFile>>, ApiError> {
    let files = super::list(&app, &section).await;
    files.map(Json).map_err(file_error)
}

#[derive(Deserialize)]
struct Upload {
    name: String,
    #[serde(default)]
    secret: bool,
    #[serde(default)]
    replace: bool,
    /// See `NewFile`.
    seen: Option<String>,
}

/// The body is the content, whatever type the browser gives to it.
async fn upload_file(
    State(app): State<App>,
    section: Section,
    upload: Result<Query<Upload>, QueryRejection>,
    content: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<StoredFile>), ApiError> {
    let Query(upload) = upload.map_err(|_| {
        let problem = "Say the name of the file, and true or false for secret and replace.";
        file_error(FileError::Invalid(problem.to_owned()).into())
    })?;
    let content = content.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            return file_error(FileError::TooLarge.into());
        }
        let problem = "The upload was broken off.";
        ApiError::new(rejection.status(), "bad_request", problem)
    })?;
    let new = NewFile {
        name: upload.name,
        content: content.into(),
        secret: upload.secret,
        replace: upload.replace,
        seen: upload.seen,
        over_other_kinds: true,
    };
    let file = super::save(&app, &section, &Writer::Operator, new).await;
    let file = file.map_err(file_error)?;
    Ok((StatusCode::CREATED, Json(file)))
}

/// The browser only ever stores it, because it can be a page with a script.
async fn download_file(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (name, file) = super::download(&app, &id).await.map_err(file_error)?;
    let Some(mut file) = file else {
        let message = "The content of this file is missing.";
        return Err(ApiError::new(StatusCode::NOT_FOUND, "not_found", message));
    };
    let read = move || {
        let mut content = Vec::new();
        file.read_to_end(&mut content).map(|_| content)
    };
    let content = spawn_blocking(read).await.map_err(anyhow::Error::from)?;
    let content = content.context("cannot read the content of a file")?;
    let headers = [
        (CONTENT_DISPOSITION, attachment(&name)),
        (CONTENT_TYPE, "application/octet-stream".to_owned()),
        (X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        // It can be secret, and another one can take its place.
        (CACHE_CONTROL, "no-store".to_owned()),
    ];
    Ok((headers, content).into_response())
}

/// The header that gives a download its name: once as well as ASCII can do it, and once
/// for the browsers of today, as in RFC 8187.
fn attachment(name: &str) -> String {
    let plain: String = name
        .chars()
        .map(|c| match c {
            '"' | '\\' | '%' => '_',
            ' '..='~' => c,
            _ => '_',
        })
        .collect();
    let mut encoded = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            encoded.push(byte.into());
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{encoded}")
}

#[derive(Deserialize)]
struct NewSecret {
    secret: bool,
}

async fn set_secret(
    State(app): State<App>,
    Path(id): Path<String>,
    body: Result<Json<NewSecret>, JsonRejection>,
) -> Result<Json<StoredFile>, ApiError> {
    let NewSecret { secret } = parsed_or("invalid_file", body)?;
    let file = super::set_secret(&app, &id, secret).await;
    file.map(Json).map_err(file_error)
}

async fn delete_file(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    super::delete(&app, &id).await.map_err(file_error)?;
    Ok(StatusCode::NO_CONTENT)
}
