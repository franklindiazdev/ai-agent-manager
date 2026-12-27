use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure};
use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use axum::extract::{Request, State};
use axum::http::header::{COOKIE, HOST, ORIGIN};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::api::{ApiError, App};
use crate::config::Config;
use crate::db::Db;

const MIN_PASSWORD_CHARS: usize = 10;
const SESSION_COOKIE: &str = "am_session";
const SESSION_DAYS: u32 = 30;
const MAX_FAILURES: u32 = 5;
const WAIT: Duration = Duration::from_secs(30);
/// The current time in the form `expires_at` is stored in, so text compares.
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%SZ', 'now')";

/// Refuses a password that is too short to be set.
pub fn check_password(password: &str) -> anyhow::Result<()> {
    ensure!(
        password.chars().count() >= MIN_PASSWORD_CHARS,
        "the password must have at least {MIN_PASSWORD_CHARS} characters"
    );
    Ok(())
}

/// Stores the argon2id hash of the operator's password, replacing any earlier
/// one, and ends every session.
pub async fn set_password(db: &Db, password: &str) -> anyhow::Result<()> {
    check_password(password)?;
    let password = password.to_owned();
    let hash = tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
            .map_err(|e| anyhow!("cannot hash the password: {e}"))
    })
    .await??;
    db.call(move |c| {
        let transaction = c.transaction()?;
        transaction.execute(
            "INSERT INTO settings (key, value) VALUES ('password_hash', ?1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [hash],
        )?;
        transaction.execute("DELETE FROM logins", [])?;
        transaction.commit()?;
        Ok(())
    })
    .await
}

/// Whether `init` has set a password.
pub async fn has_password(db: &Db) -> anyhow::Result<bool> {
    Ok(password_hash(db).await?.is_some())
}

async fn password_hash(db: &Db) -> anyhow::Result<Option<String>> {
    db.call(|c| {
        Ok(c.query_row(
            "SELECT value FROM settings WHERE key = 'password_hash'",
            [],
            |r| r.get(0),
        )
        .optional()?)
    })
    .await
}

/// Starts a session if the password is right, and returns its token.
pub(crate) async fn login(db: &Db, password: String) -> anyhow::Result<Option<String>> {
    let Some(hash) = password_hash(db).await? else {
        return Ok(None);
    };
    let stored = hash.clone();
    let right = tokio::task::spawn_blocking(move || {
        Argon2::default()
            .verify_password(password.as_bytes(), stored.as_str())
            .is_ok()
    })
    .await?;
    if !right {
        return Ok(None);
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("cannot create a login token: {e}"))?;
    let token = hex(&bytes);
    let token_hash = hash_token(&token);
    let created = db
        .call(move |c| {
            c.execute(&format!("DELETE FROM logins WHERE expires_at <= {NOW}"), [])?;
            // No session if the password changed while it was being checked.
            Ok(c.execute(
                &format!(
                    "INSERT INTO logins (token_hash, expires_at)
                     SELECT ?1, strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '+{SESSION_DAYS} days')
                     FROM settings WHERE key = 'password_hash' AND value = ?2"
                ),
                params![token_hash, hash],
            )?)
        })
        .await?;
    Ok((created == 1).then_some(token))
}

/// Ends the session of this request, if it has one.
pub(crate) async fn logout(db: &Db, headers: &HeaderMap) -> anyhow::Result<()> {
    let Some(token_hash) = session_token(headers).map(hash_token) else {
        return Ok(());
    };
    db.call(move |c| {
        c.execute("DELETE FROM logins WHERE token_hash = ?1", [token_hash])?;
        Ok(())
    })
    .await
}

/// The session a request belongs to. It may have ended since.
pub(crate) struct Session {
    token_hash: String,
}

impl Session {
    pub(crate) fn of(headers: &HeaderMap) -> Option<Session> {
        session_token(headers).map(|token| Session {
            token_hash: hash_token(token),
        })
    }

    /// Looks in the database, so that changes made by other processes count.
    pub(crate) async fn is_valid(&self, db: &Db) -> anyhow::Result<bool> {
        let token_hash = self.token_hash.clone();
        db.call(move |c| {
            Ok(c.query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM logins
                     WHERE token_hash = ?1 AND expires_at > {NOW})"
                ),
                [token_hash],
                |r| r.get(0),
            )?)
        })
        .await
    }
}

async fn logged_in(db: &Db, headers: &HeaderMap) -> anyhow::Result<bool> {
    match Session::of(headers) {
        Some(session) => session.is_valid(db).await,
        None => Ok(false),
    }
}

fn session_token(headers: &HeaderMap) -> Option<&str> {
    cookie_value(headers, SESSION_COOKIE)
}

/// What the browser sent for the cookie with this name.
pub(crate) fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(name)?.strip_prefix('='))
}

fn hash_token(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The `Set-Cookie` value that hands a new session to the browser.
pub(crate) fn session_cookie(token: &str, request: &HeaderMap) -> String {
    cookie(token, SESSION_DAYS * 24 * 60 * 60, request)
}

/// The `Set-Cookie` value that removes the session from the browser.
pub(crate) fn expired_cookie(request: &HeaderMap) -> String {
    cookie("", 0, request)
}

fn cookie(value: &str, max_age: u32, request: &HeaderMap) -> String {
    // A reverse proxy that serves HTTPS says so in this header.
    let https = request
        .get("x-forwarded-proto")
        .is_some_and(|proto| proto.as_bytes().eq_ignore_ascii_case(b"https"));
    let secure = if https { "; Secure" } else { "" };
    format!(
        "{SESSION_COOKIE}={value}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}{secure}"
    )
}

/// Counts failed logins. It is one count for everyone, because behind a reverse
/// proxy all requests come from the same address.
#[derive(Clone, Default)]
pub(crate) struct Attempts(Arc<Mutex<Failures>>);

#[derive(Default)]
struct Failures {
    count: u32,
    last: Option<Instant>,
}

impl Attempts {
    /// Whether a password may be checked now. The attempt counts as a failure
    /// until `reset`, so guesses sent together cannot all slip through.
    pub(crate) fn allow(&self) -> bool {
        self.lock().allow(Instant::now())
    }

    /// Forgets the failures, after a successful login.
    pub(crate) fn reset(&self) {
        *self.lock() = Failures::default();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Failures> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Failures {
    fn allow(&mut self, now: Instant) -> bool {
        if self
            .last
            .is_some_and(|last| now.duration_since(last) >= WAIT)
        {
            self.count = 0;
        }
        if self.count >= MAX_FAILURES {
            return false;
        }
        self.count += 1;
        self.last = Some(now);
        true
    }
}

pub(crate) fn is_api(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

/// Runs before every request: the `Host` header, the `Origin` of anything that
/// can change something, and the login for the API.
pub(crate) async fn guard(State(app): State<App>, request: Request, next: Next) -> Response {
    // Borrowed piece by piece: the future cannot hold the whole request.
    let (method, path) = (request.method(), request.uri().path());
    match check(&app, method, path, request.headers()).await {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}

async fn check(
    app: &App,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
) -> Result<(), ApiError> {
    // A page that points its own domain name at this computer sends that name.
    if !single(headers, HOST).is_some_and(|host| host.is_some_and(|h| allowed(&app.config, h))) {
        return Err(ApiError::new(
            StatusCode::MISDIRECTED_REQUEST,
            "unknown_host",
            "This host name is not allowed. See AGENT_MANAGER_ALLOWED_HOSTS.",
        ));
    }

    if method != Method::GET && method != Method::HEAD && !same_origin(&app.config, headers) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "cross_origin",
            "Requests from other sites are not allowed.",
        ));
    }

    let open = method == Method::POST && path == "/api/login";
    if is_api(path) && !open && !logged_in(&app.db, headers).await? {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Log in first.",
        ));
    }
    Ok(())
}

/// The value of a header that may appear once. `None` if it is repeated or is
/// not text.
fn single(headers: &HeaderMap, name: HeaderName) -> Option<Option<&str>> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (None, _) => Some(None),
        (Some(value), None) => value.to_str().ok().map(Some),
        _ => None,
    }
}

fn allowed(config: &Config, host: &str) -> bool {
    let port = config.port;
    host.eq_ignore_ascii_case(&format!("127.0.0.1:{port}"))
        || host.eq_ignore_ascii_case(&format!("localhost:{port}"))
        || config
            .allowed_hosts
            .iter()
            .any(|allowed| host.eq_ignore_ascii_case(allowed))
}

fn same_origin(config: &Config, headers: &HeaderMap) -> bool {
    match single(headers, ORIGIN) {
        Some(Some(origin)) => origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"))
            .is_some_and(|host| allowed(config, host)),
        // Without an Origin, the browser may still say where a request is from.
        Some(None) => matches!(
            single(headers, HeaderName::from_static("sec-fetch-site")),
            Some(None | Some("same-origin" | "none"))
        ),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_after_five_failures_ends() {
        let start = Instant::now();
        let mut failures = Failures::default();

        for _ in 0..5 {
            assert!(failures.allow(start));
        }
        // Refused attempts do not make the wait longer.
        assert!(!failures.allow(start + Duration::from_secs(29)));
        assert!(failures.allow(start + Duration::from_secs(30)));
    }
}
