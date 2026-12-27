//! The servers where an agent may use its key, and how keys are shown.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use ssh_key::public::KeyData;
use ssh_key::{Algorithm, HashAlg, PublicKey};

use crate::access::{ascii_name, is_address, parse_port, with_port};
use crate::words::quoted;

use super::SshError;

/// What most systems take.
pub(super) const MAX_USER_BYTES: usize = 256;
const SSH_PORT: u16 = 22;

/// A user on a server.
#[derive(Clone, Debug, PartialEq)]
pub struct Login {
    pub user: String,
    /// In lower case and with only ASCII characters, or an address.
    pub host: String,
    pub port: u16,
}

impl Login {
    /// Understands a login as people type or paste it, also the address of a Git
    /// repository.
    pub fn parse(text: &str) -> Result<Login, SshError> {
        let text = text.trim();
        let (text, is_url) = match text.strip_prefix("ssh://") {
            Some(rest) => (rest, true),
            None => (text, false),
        };
        // In a URL, the path begins at the first slash.
        let text = match is_url {
            true => text.split('/').next().unwrap_or_default(),
            false => text,
        };
        let incomplete = || {
            SshError::Invalid(
                "Write the user and the server, such as deploy@example.com.".to_owned(),
            )
        };
        // The path of a repository can have an `@`, too.
        let before_path = text.split('/').next().unwrap_or_default();
        let at = before_path.rfind('@').or_else(|| text.rfind('@'));
        let at = at.ok_or_else(incomplete)?;
        let (user, server) = (&text[..at], &text[at + 1..]);
        // As in `github.com:me/a@b.git`, where all of this is an address without a user.
        let is_repository = user
            .split_once(':')
            .is_some_and(|(_, path)| path.contains('/'));
        if user.is_empty() || server.is_empty() || is_repository {
            return Err(incomplete());
        }
        // `ssh` would take a name with a hyphen at the start for an option.
        let is_user = user.len() <= MAX_USER_BYTES
            && user.bytes().all(|b| b.is_ascii_graphic())
            && !user.starts_with('-');
        if !is_user {
            let problem = format!("{} is not a user name for SSH.", quoted(user));
            return Err(SshError::Invalid(problem));
        }
        let (host, port) = parse_server(server.trim_end_matches('/'))?;
        Ok(Login {
            user: user.to_owned(),
            host: host.ok_or_else(incomplete)?,
            port,
        })
    }

    /// How `ssh` looks for the server in `ssh_known_hosts`.
    pub fn known_hosts_name(&self) -> String {
        match self.port {
            SSH_PORT => self.host.clone(),
            port => format!("[{}]:{port}", self.host),
        }
    }
}

impl fmt::Display for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (user, host) = (&self.user, &self.host);
        match self.port {
            SSH_PORT => write!(f, "{user}@{host}"),
            port => write!(f, "{user}@{}", with_port(host, port)),
        }
    }
}

/// The host and the port of what is after the `@`. No host if there is no name.
fn parse_server(server: &str) -> Result<(Option<String>, u16), SshError> {
    // Without brackets, all colons belong to an IPv6 address.
    if let Ok(address) = server.parse::<Ipv6Addr>() {
        return Ok((Some(address.to_string()), SSH_PORT));
    }
    let bracketed = server
        .strip_prefix('[')
        .and_then(|rest| rest.split_once(']'));
    let (name, rest) = match bracketed {
        Some((address, after)) => match (address.parse::<Ipv6Addr>(), after.strip_prefix(':')) {
            (Ok(_), rest) if rest.is_some() || after.is_empty() => (address, rest),
            _ => return Err(not_a_name(server)),
        },
        None => match server.split_once(':') {
            Some((name, rest)) => (name, Some(rest)),
            None => (server, None),
        },
    };
    let host = match name.parse::<Ipv6Addr>() {
        Ok(address) => address.to_string(),
        Err(_) => {
            let name = name.strip_suffix('.').unwrap_or(name);
            if name.is_empty() {
                return Ok((None, SSH_PORT));
            }
            checked_name(name)?
        }
    };
    // In `git@example.com:me/shop.git`, a path follows the colon, and not a port.
    let port = match rest.filter(|rest| !rest.contains('/') && !rest.ends_with(".git")) {
        Some(port) => parse_port(&host, port).map_err(SshError::Invalid)?,
        None => SSH_PORT,
    };
    Ok((Some(host), port))
}

fn checked_name(name: &str) -> Result<String, SshError> {
    let host = ascii_name(name).ok_or_else(|| not_a_name(name))?;
    let problem = if is_address(&host) {
        if host.parse::<Ipv4Addr>().is_ok() {
            return Ok(host);
        }
        format!("{host} is not a usual address. Write it like 203.0.113.7.")
    } else if !host.contains('.') {
        format!("{host} has no dot. Write the whole name of the server, such as example.com.")
    } else {
        return Ok(host);
    };
    Err(SshError::Invalid(problem))
}

fn not_a_name(name: &str) -> SshError {
    SshError::Invalid(format!(
        "{name} is not the name of a server. Write it like example.com."
    ))
}

/// A server where an agent may use its key.
#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub id: String,
    pub login: Login,
    /// The keys that it had when the operator added it.
    pub host_keys: Vec<PublicKey>,
}

/// The type of a key and its fingerprint, as `ssh-keygen -l` writes them.
pub fn shown(key: &KeyData) -> (&'static str, String) {
    let kind = match key.algorithm() {
        Algorithm::Ed25519 => "ED25519",
        Algorithm::Ecdsa { .. } => "ECDSA",
        Algorithm::Rsa { .. } => "RSA",
        // No server with such a key is added.
        _ => "SSH",
    };
    (kind, key.fingerprint(HashAlg::Sha256).to_string())
}

/// The text for `ssh_known_hosts`, a line for each key of each server.
pub fn known_hosts(servers: &[Server]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for server in servers {
        let name = server.login.known_hosts_name();
        for key in &server.host_keys {
            // Without the comment, and it cannot fail for a key that was read.
            let Ok(key) = PublicKey::from(key.key_data().clone()).to_openssh() else {
                continue;
            };
            let line = format!("{name} {key}\n");
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
    }
    lines.concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED25519: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFknEQwtwhiGAdcuxMxkJKICHQWfk0HAYYGMI47kjji9";
    const ECDSA: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBPlAUcRjSNsRO3ZOqv0p3U6EArSIYA7yZxsNDFDrdk4bHLOm1nFN5Z93r/s8tTl2cG+fRHQHI0Hv6jeQcpSl9L0=";
    const RSA: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQChY20U5LcPNsIe8bWmQRC7BUYBo1KuhtmnJRNeTai63ngQrBkXZ+0Y1ImXSAMd62rQNeX3gIaCLDxCq+yP6aYWgPgtx4TWcJPPTQ2loTmKjQ0XlGV/eLiynvBykGEROh8iPL6eUncSrv9NUa8EWJRfG5l6/W3PqLAfrD5r5GZXGos0phsck9LeNs5px9oWKA+CdTaum0ShL7qfOTg+XOJ5VeVu50iJGZtIl/dQqIaHbb52Ji9QYENsFzfH3RZAKMoehgOgd/3tQmAh86oJqz95rOBzkdABFPVJTehG4ZB5WTL4ajmfZXSj7lNhd/24Pip/yx3PCCqvpPkuVGc2LBIn";

    fn server(login: &str, host_keys: &[&str]) -> Server {
        let host_keys = host_keys.iter().map(|line| {
            // A comment is not part of the key.
            PublicKey::from_openssh(&format!("{line} root@example")).unwrap()
        });
        Server {
            id: login.to_owned(),
            login: Login::parse(login).unwrap(),
            host_keys: host_keys.collect(),
        }
    }

    #[test]
    fn logins_are_understood_as_people_paste_them() {
        for (text, user, host, port, shown) in [
            (
                "deploy@example.com",
                "deploy",
                "example.com",
                22,
                "deploy@example.com",
            ),
            (
                "  git@GitHub.com ",
                "git",
                "github.com",
                22,
                "git@github.com",
            ),
            (
                "me@example.com:2222",
                "me",
                "example.com",
                2222,
                "me@example.com:2222",
            ),
            (
                "git@github.com:me/shop.git",
                "git",
                "github.com",
                22,
                "git@github.com",
            ),
            (
                "ssh://git@github.com/me/shop.git",
                "git",
                "github.com",
                22,
                "git@github.com",
            ),
            (
                "ssh://me@example.com:2222/",
                "me",
                "example.com",
                2222,
                "me@example.com:2222",
            ),
            ("me@203.0.113.7", "me", "203.0.113.7", 22, "me@203.0.113.7"),
            ("me@2001:db8::1", "me", "2001:db8::1", 22, "me@2001:db8::1"),
            (
                "me@[2001:db8::1]:2222",
                "me",
                "2001:db8::1",
                2222,
                "me@[2001:db8::1]:2222",
            ),
            // A path can begin like a port, and a repository need not be in a folder.
            (
                "git@example.com:2024/shop.git",
                "git",
                "example.com",
                22,
                "git@example.com",
            ),
            (
                "git@example.com:shop.git",
                "git",
                "example.com",
                22,
                "git@example.com",
            ),
            (
                "git@example.com:me/a@b.git",
                "git",
                "example.com",
                22,
                "git@example.com",
            ),
            (
                "ssh://git@example.com/me/a@b.git",
                "git",
                "example.com",
                22,
                "git@example.com",
            ),
            (
                "me@corp.com@example.com.",
                "me@corp.com",
                "example.com",
                22,
                "me@corp.com@example.com",
            ),
            // Only a colon and then a slash make it the address of a repository.
            (
                "corp:me@example.com",
                "corp:me",
                "example.com",
                22,
                "corp:me@example.com",
            ),
            (
                "corp/me@example.com",
                "corp/me",
                "example.com",
                22,
                "corp/me@example.com",
            ),
            (
                "corp/me:x@example.com",
                "corp/me:x",
                "example.com",
                22,
                "corp/me:x@example.com",
            ),
        ] {
            let login = Login::parse(text).unwrap();
            assert_eq!(
                (&*login.user, &*login.host, login.port),
                (user, host, port),
                "{text}"
            );
            assert_eq!(login.to_string(), shown);
        }
    }

    #[test]
    fn what_is_no_login_is_refused() {
        const WRITE: &str = "Write the user and the server, such as deploy@example.com.";
        for (text, message) in [
            ("", WRITE),
            ("example.com", WRITE),
            ("@example.com", WRITE),
            ("me@", WRITE),
            // The `@` is in the path of the repository.
            ("github.com:me/a@b.git", WRITE),
            ("github.com:a/b/c@d.example", WRITE),
            (
                "me@server",
                "server has no dot. Write the whole name of the server, such as example.com.",
            ),
            (
                "me@exa_mple.com",
                "exa_mple.com is not the name of a server. Write it like example.com.",
            ),
            (
                "me@127.1",
                "127.1 is not a usual address. Write it like 203.0.113.7.",
            ),
            (
                "me@example.com:0",
                "The port of example.com must be a number from 1 to 65535.",
            ),
            (
                "me@example.com:22x",
                "The port of example.com must be a number from 1 to 65535.",
            ),
            (
                "me you@example.com",
                "\"me you\" is not a user name for SSH.",
            ),
            (
                "-oProxyCommand=x@example.com",
                "\"-oProxyCommand=x\" is not a user name for SSH.",
            ),
        ] {
            let error = Login::parse(text).unwrap_err();
            assert!(matches!(error, SshError::Invalid(_)), "{text}: {error:?}");
            assert_eq!(error.to_string(), message, "{text}");
        }
        let long = format!("{}@example.com", "a".repeat(257));
        assert!(Login::parse(&long).is_err());
        assert!(Login::parse(&long[1..]).is_ok());
    }

    #[test]
    fn known_hosts_has_a_line_for_each_key() {
        let keys = [ED25519, ECDSA];
        let both = [
            server("deploy@example.com", &keys),
            server("git@example.com:2222", &keys),
        ];
        let expected = format!(
            "example.com {ED25519}\nexample.com {ECDSA}\n\
             [example.com]:2222 {ED25519}\n[example.com]:2222 {ECDSA}\n"
        );
        assert_eq!(known_hosts(&both), expected);

        // Two users of one server have the same keys.
        let same = [
            server("deploy@example.com", &keys),
            server("git@example.com", &keys),
        ];
        assert_eq!(
            known_hosts(&same),
            format!("example.com {ED25519}\nexample.com {ECDSA}\n")
        );
        assert_eq!(known_hosts(&[]), "");
    }

    #[test]
    fn a_key_is_shown_by_its_type_and_fingerprint() {
        for (line, kind, fingerprint) in [
            (
                ED25519,
                "ED25519",
                "SHA256:Or1POXvEJ8lJbn2oZiPYB2S/mSEjOp+qhQpfj/Zuazo",
            ),
            (
                ECDSA,
                "ECDSA",
                "SHA256:b3NpcOm9VNIkBcEX8o4lmtfv7tv8MonLuTkifgwja5w",
            ),
            (
                RSA,
                "RSA",
                "SHA256:WDdoo34Y2yXpsmjFzGPgI41Hc9nW4Msu2lz1jrpUa2c",
            ),
        ] {
            let key = PublicKey::from_openssh(line).unwrap();
            assert_eq!(shown(key.key_data()), (kind, fingerprint.to_owned()));
        }
    }
}
