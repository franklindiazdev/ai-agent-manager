//! The rules of the SSH agent for one connection to it, and how its messages are written.
//!
//! What asks is a command, and the agent that runs it may have been fooled. So nothing is
//! signed because a program says where it goes: only what a server from the list has
//! signed itself shows that.

use signature::Verifier;
use ssh_key::encoding::{self, Decode, Decoder, Encode};
use ssh_key::public::KeyData;
use ssh_key::{Algorithm, PublicKey, Signature};

use crate::words::quoted;

use super::server::MAX_USER_BYTES;
use super::{Grant, Login, Server, Use, shown};

pub(super) const FAILURE: u8 = 5;
pub(super) const SUCCESS: u8 = 6;
const LIST: u8 = 11;
const LIST_ANSWER: u8 = 12;
const SIGN: u8 = 13;
const SIGN_ANSWER: u8 = 14;
const EXTENSION: u8 = 27;
pub(super) const EXTENSION_FAILURE: u8 = 28;

/// How `ssh` says to which server it is connected.
const BIND: &[u8] = b"session-bind@openssh.com";
/// The number of a request for a login in the protocol of SSH.
const LOGIN_REQUEST: u8 = 50;
const SERVICE: &[u8] = b"ssh-connection";
const METHOD: &[u8] = b"publickey";
/// The method that also names the key of the server.
const HOSTBOUND_METHOD: &[u8] = b"publickey-hostbound-v00@openssh.com";
const ALGORITHM: &[u8] = b"ecdsa-sha2-nistp256";

const NO_BIND: &str =
    "the program did not say which server it is, as OpenSSH does since version 8.9";
const NOT_PROVED: &str = "the server did not prove its key";
const FROM_ANOTHER_SERVER: &str = "the key cannot be used from another server";
const NO_GRANT: &str = "the agent may not use its key any more";
const NOT_A_LOGIN: &str = "it was not a request for a login";
const NOT_LISTED: &str = "not in the list";

/// What a program asks for. The fields are not read yet.
pub(super) enum Request<'a> {
    List,
    Bind(&'a [u8]),
    Sign(&'a [u8]),
    OtherExtension,
    Other,
}

impl Request<'_> {
    pub fn parse(message: &[u8]) -> Request<'_> {
        match message {
            [LIST] => Request::List,
            [SIGN, fields @ ..] => Request::Sign(fields),
            [EXTENSION, fields @ ..] => match bind_fields(fields) {
                Some(fields) => Request::Bind(fields),
                None => Request::OtherExtension,
            },
            _ => Request::Other,
        }
    }
}

/// What is after the name of an extension, if that is the one for a bind.
fn bind_fields(extension: &[u8]) -> Option<&[u8]> {
    let mut reader = Decoder::from_bytes(extension).ok()?;
    let is_bind = string(&mut reader)? == BIND;
    let fields = reader.read_slice(reader.remaining_len()).ok()?;
    is_bind.then_some(fields)
}

/// What is known about one connection.
pub(super) enum Connection {
    /// The program has not said yet to which server it is connected.
    Unbound,
    /// The server with this key has signed this session.
    Bound {
        host_key: KeyData,
        session_id: Vec<u8>,
    },
    /// Nothing is signed any more, for this reason. The program at the other end of
    /// `ssh -A` writes to the same connection, after the bind that says so. A good bind of
    /// its own must not help it.
    Spoiled(&'static str),
}

/// What may be signed, and with the key of which grant.
pub(super) struct Allowed<'a> {
    pub grant: &'a Grant,
    pub login: String,
    pub data: &'a [u8],
}

impl Connection {
    /// Takes what the program says about its server. The error is the reason why that is
    /// refused, and with it everything that follows.
    pub fn bind(&mut self, fields: &[u8]) -> Result<(), &'static str> {
        let bound = match self {
            Connection::Unbound => check_bind(fields),
            Connection::Bound { .. } => Err(FROM_ANOTHER_SERVER),
            Connection::Spoiled(reason) => Err(*reason),
        };
        let refused = bound.as_ref().err().copied();
        *self = bound.unwrap_or_else(Connection::Spoiled);
        refused.map_or(Ok(()), Err)
    }

    /// Whether a request to sign is for a login that the grant has now.
    pub fn check<'a>(
        &self,
        fields: &'a [u8],
        grant: Option<&'a Grant>,
    ) -> Result<Allowed<'a>, Use> {
        let (host_key, session_id) = match self {
            Connection::Unbound => return Err(Use::refused(None, NO_BIND)),
            Connection::Spoiled(reason) => return Err(Use::refused(None, *reason)),
            Connection::Bound {
                host_key,
                session_id,
            } => (host_key, session_id),
        };
        let grant = grant.ok_or_else(|| Use::refused(None, NO_GRANT))?;
        let own_key = grant.key.public.key_data();
        let (user, data) = parse_login(fields, own_key, host_key, session_id)
            .ok_or_else(|| Use::refused(None, NOT_A_LOGIN))?;

        let has_key = |server: &&Server| server.host_keys.iter().any(|k| k.key_data() == host_key);
        let mut servers = grant.servers.iter().filter(has_key);
        // Several names can lead to one server. Which of them it was, nobody can tell.
        let Some(first) = servers.clone().next() else {
            let (user, (kind, fingerprint)) = (shown_user(user), shown(host_key));
            let reason =
                format!("{user} on a server that is not in the list ({kind} {fingerprint})");
            return Err(Use::refused(None, reason));
        };
        match servers.find(|server| server.login.user.as_bytes() == user) {
            Some(server) => Ok(Allowed {
                grant,
                login: shown_login(user, &server.login),
                data,
            }),
            None => {
                let login = shown_login(user, &first.login);
                Err(Use::refused(Some(login), NOT_LISTED))
            }
        }
    }
}

fn check_bind(fields: &[u8]) -> Result<Connection, &'static str> {
    let bind = Bind::parse(fields).ok_or(NOT_PROVED)?;
    if bind.is_forwarding {
        return Err(FROM_ANOTHER_SERVER);
    }
    Ok(Connection::Bound {
        host_key: bind.proved_key().ok_or(NOT_PROVED)?,
        session_id: bind.session_id.to_vec(),
    })
}

struct Bind<'a> {
    host_key: &'a [u8],
    session_id: &'a [u8],
    signature: &'a [u8],
    is_forwarding: bool,
}

impl Bind<'_> {
    fn parse(fields: &[u8]) -> Option<Bind<'_>> {
        let mut reader = Decoder::from_bytes(fields).ok()?;
        let bind = Bind {
            host_key: string(&mut reader)?,
            session_id: string(&mut reader)?,
            signature: string(&mut reader)?,
            is_forwarding: bool::decode(&mut reader).ok()?,
        };
        reader.finish(bind).ok()
    }

    /// The key of the server, if the server has signed the session with it. Without this,
    /// a program could name a server from the list and be connected to another one.
    fn proved_key(&self) -> Option<KeyData> {
        let key = PublicKey::from_bytes(self.host_key).ok()?;
        // A key can be written in several ways, but a server uses only this one.
        if key.to_bytes().ok()? != self.host_key {
            return None;
        }
        let signature = Signature::try_from(self.signature).ok()?;
        // Certificates and keys in security sticks have other rules. A signature with
        // SHA-1 proves nothing. `ssh-key` refuses it as well, but not if another crate
        // turns on its feature for that.
        let is_usual = matches!(
            key.key_data(),
            KeyData::Ed25519(_) | KeyData::Ecdsa(_) | KeyData::Rsa(_)
        ) && signature.algorithm() != Algorithm::Rsa { hash: None };
        let key = KeyData::from(key);
        (is_usual && key.verify(self.session_id, &signature).is_ok()).then_some(key)
    }
}

/// The user and the data of a request to sign, if that is exactly a login with this key,
/// in this session with this server. The same key could sign other things, such as files,
/// so anything unusual is refused.
fn parse_login<'a>(
    fields: &'a [u8],
    own_key: &KeyData,
    host_key: &KeyData,
    session_id: &[u8],
) -> Option<(&'a [u8], &'a [u8])> {
    let mut request = Decoder::from_bytes(fields).ok()?;
    let key = string(&mut request)?;
    let data = string(&mut request)?;
    // The flags choose a hash, but only for RSA.
    u32::decode(&mut request).ok()?;
    request.ensure_finished().ok()?;

    let mut parts = Decoder::from_bytes(data).ok()?;
    let session = string(&mut parts)?;
    let kind = u8::decode(&mut parts).ok()?;
    let user = string(&mut parts)?;
    let service = string(&mut parts)?;
    let method = string(&mut parts)?;
    let has_signature = u8::decode(&mut parts).ok()?;
    let algorithm = string(&mut parts)?;
    let key_in_data = string(&mut parts)?;
    let is_same_server = match method {
        METHOD => true,
        HOSTBOUND_METHOD => string(&mut parts)? == host_key.encode_vec().ok()?,
        _ => return None,
    };
    parts.ensure_finished().ok()?;

    let own_key = own_key.encode_vec().ok()?;
    let is_login = key == own_key
        && key_in_data == own_key
        && session == session_id
        && kind == LOGIN_REQUEST
        && user.len() <= MAX_USER_BYTES
        && service == SERVICE
        && has_signature == 1
        && algorithm == ALGORITHM
        && is_same_server;
    is_login.then_some((user, data))
}

/// The next string of SSH, which is any bytes with their length before them.
fn string<'a>(reader: &mut Decoder<&'a [u8]>) -> Option<&'a [u8]> {
    reader.read_string_bytes_ref().ok()
}

fn shown_login(user: &[u8], server: &Login) -> String {
    let login = Login {
        user: shown_user(user),
        ..server.clone()
    };
    login.to_string()
}

/// The program chooses the name, so it could be a whole sentence.
fn shown_user(user: &[u8]) -> String {
    let user = String::from_utf8_lossy(user);
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    match !user.is_empty() && user.chars().all(is_plain) {
        true => user.into_owned(),
        false => quoted(user),
    }
}

/// The answer to a request for the list of keys.
pub(super) fn list_answer(key: Option<&PublicKey>) -> encoding::Result<Vec<u8>> {
    let mut answer = vec![LIST_ANSWER];
    u32::from(key.is_some()).encode(&mut answer)?;
    if let Some(key) = key {
        key.key_data().encode_prefixed(&mut answer)?;
        key.comment().as_bytes().encode(&mut answer)?;
    }
    Ok(answer)
}

/// The answer to a request to sign.
pub(super) fn sign_answer(signature: &Signature) -> encoding::Result<Vec<u8>> {
    let mut answer = vec![SIGN_ANSWER];
    signature.encode_prefixed(&mut answer)?;
    Ok(answer)
}
