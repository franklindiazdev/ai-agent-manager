//! Asks a server for its host keys, with `ssh-keyscan`.

use std::net::SocketAddr;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use ssh_key::{Algorithm, PublicKey};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::{Instant, timeout_at};

use crate::access::with_port;
use crate::sandbox::{Gate, system_program};

use super::{Login, SshError};

/// For the whole look-up, with the one of the name.
const TIME_LIMIT: Duration = Duration::from_secs(10);
/// For one address, in seconds, so that there is time for another one.
const ADDRESS_SECONDS: &str = "5";
/// The server decides what `ssh-keyscan` says.
const MAX_OUTPUT_BYTES: u64 = 64 << 10;

/// The host keys that the server of a login has now.
///
/// They decide later for which servers the app signs. So `ssh-keyscan` gets an address that
/// the gate has checked, and never the name, which could lead elsewhere by now.
pub async fn host_keys(login: &Login, gate: &Gate) -> Result<Vec<PublicKey>, SshError> {
    host_keys_within(TIME_LIMIT, login, gate).await
}

/// [`host_keys`] with another time limit, for tests.
async fn host_keys_within(
    time_limit: Duration,
    login: &Login,
    gate: &Gate,
) -> Result<Vec<PublicKey>, SshError> {
    let Login { host, port, .. } = login;
    let deadline = Instant::now() + time_limit;
    let addresses = timeout_at(deadline, gate.addresses(host, *port)).await;
    let addresses = addresses
        .map_err(|_| {
            // No server was asked.
            SshError::NoHostKey(format!(
                "The name service did not answer for {host} in time. Try again."
            ))
        })?
        .map_err(|refusal| SshError::Invalid(format!("{refusal} Commands cannot reach it.")))?;
    let program = system_program("ssh-keyscan");
    if !program.is_file() {
        let missing = "ssh-keyscan is missing. Install the OpenSSH client.";
        return Err(SshError::NoHostKey(missing.to_owned()));
    }
    for address in addresses {
        let Ok(output) = timeout_at(deadline, scan(&program, address)).await else {
            break;
        };
        let keys = parse(&output);
        if !keys.is_empty() {
            return Ok(keys);
        }
    }
    let server = with_port(host, port);
    Err(SshError::NoHostKey(format!(
        "{server} gave no key of an SSH server. Check the name and the port."
    )))
}

/// What `ssh-keyscan` prints about an address. Empty if it cannot be started.
async fn scan(program: &Path, address: SocketAddr) -> String {
    let mut command = Command::new(program);
    command
        .args(["-T", ADDRESS_SECONDS, "-p", &address.port().to_string()])
        .args(["-t", "ed25519,ecdsa,rsa", &address.ip().to_string()])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(mut keyscan) = command.spawn() else {
        return String::new();
    };
    let mut output = Vec::new();
    if let Some(stdout) = keyscan.stdout.take() {
        // What was read before an error counts.
        let _ = stdout.take(MAX_OUTPUT_BYTES).read_to_end(&mut output).await;
    }
    String::from_utf8_lossy(&output).into_owned()
}

/// The keys of the usual types in the output of `ssh-keyscan`, each once, the ones that are
/// best first.
fn parse(output: &str) -> Vec<PublicKey> {
    let mut keys: Vec<(u8, PublicKey)> = Vec::new();
    for line in output.lines().filter(|line| !line.starts_with('#')) {
        // The first word is the server.
        let Some((_, key)) = line.split_once(' ') else {
            continue;
        };
        let Ok(key) = PublicKey::from_openssh(key) else {
            continue;
        };
        let rank = match key.algorithm() {
            Algorithm::Ed25519 => 0,
            Algorithm::Ecdsa { .. } => 1,
            Algorithm::Rsa { .. } => 2,
            _ => continue,
        };
        if !keys.iter().any(|(_, known)| known == &key) {
            keys.push((rank, key));
        }
    }
    keys.sort_by_key(|(rank, _)| *rank);
    keys.into_iter().map(|(_, key)| key).collect()
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;
    use crate::sandbox::Reach;

    const ED25519: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFknEQwtwhiGAdcuxMxkJKICHQWfk0HAYYGMI47kjji9";
    const ECDSA: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBPlAUcRjSNsRO3ZOqv0p3U6EArSIYA7yZxsNDFDrdk4bHLOm1nFN5Z93r/s8tTl2cG+fRHQHI0Hv6jeQcpSl9L0=";
    const RSA: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQChY20U5LcPNsIe8bWmQRC7BUYBo1KuhtmnJRNeTai63ngQrBkXZ+0Y1ImXSAMd62rQNeX3gIaCLDxCq+yP6aYWgPgtx4TWcJPPTQ2loTmKjQ0XlGV/eLiynvBykGEROh8iPL6eUncSrv9NUa8EWJRfG5l6/W3PqLAfrD5r5GZXGos0phsck9LeNs5px9oWKA+CdTaum0ShL7qfOTg+XOJ5VeVu50iJGZtIl/dQqIaHbb52Ji9QYENsFzfH3RZAKMoehgOgd/3tQmAh86oJqz95rOBzkdABFPVJTehG4ZB5WTL4ajmfZXSj7lNhd/24Pip/yx3PCCqvpPkuVGc2LBIn";
    const DSS: &str = "ssh-dss AAAAB3NzaC1kc3MAAACBAPQZzUaq0xuNxrw5PWgCa+DV2mbkX24VqSi1bK+y7dAU6FtJ7ByJei+S8VifvEyhIPwh2K6Kc2yLssX7LGmj08mg1x+HeHxSKw7XyxhS1CiRVufbCrc6O36AIyFJT1IlLCL8MpDb/FlgWeQclwes6wuQYpgVc6clRK5MktGo0hRNAAAAFQDQeAZaSAOTWpBdyrVSo76MeMumMwAAAIACcpg03tu6apcSE10HtL30gGxe2lGN3kqbVaprLSDt6p/Ecj2YBYaZr0pQq9ag7H5lkuU4ahaOAhtdu7/bB9751cu+3R22W7BYASP4hzCuwKNn7LYinyl5ufUxmofPVU8u+g83ggMMk0B0vWPpDd/egm3o0+AL6Ux6uBZUBM/1QAAAAIEAjlbBPkiPGRRGeePu74p2CXfvYEWf1+jZ2LH113LyGVu7GC0lH71QIcLZoxz/XNZ+gtIgqbaQCpu4ZcEhjFKaLLeXDA/gLocTMz7zpdaglNJaD3qPRzbeMu9YGVJle+lz81MB4UzFzZjHZRziJaEcG9XrD4P/9psHY599tXK2k6U=";

    #[test]
    fn only_usual_keys_are_taken() {
        let output = format!(
            "# example.com:22 SSH-2.0-OpenSSH_9.6\n\
             example.com {RSA}\n\
             example.com {DSS}\n\
             [example.com]:2222 {ECDSA}\n\
             nothing of use\n\
             example.com {ED25519}\n\
             example.com {RSA}\n"
        );

        let keys = parse(&output);

        let expected = [ED25519, ECDSA, RSA].map(|key| PublicKey::from_openssh(key).unwrap());
        assert_eq!(keys, expected);
    }

    /// An address of the local network, so nobody is asked.
    #[tokio::test]
    async fn a_server_that_cannot_be_reached_is_invalid() {
        let login = Login::parse("me@192.168.1.5").unwrap();
        let gate = Gate::new(Reach::Public, Vec::new());

        let error = host_keys(&login, &gate).await.unwrap_err();

        assert!(matches!(error, SshError::Invalid(_)), "{error:?}");
        assert_eq!(
            error.to_string(),
            "192.168.1.5:22 is in the local network or not public. Commands cannot reach it."
        );
    }

    /// Then no server was asked, so none can have given no key.
    #[tokio::test]
    async fn a_name_service_that_takes_too_long_is_named() {
        let gate = Gate::with_lookup(Reach::Public, Vec::new(), |_, _| Vec::new());
        let gate = gate.answering_after(Duration::from_secs(60));
        let login = Login::parse("me@server.example:2222").unwrap();

        let limit = Duration::from_millis(50);
        let error = host_keys_within(limit, &login, &gate).await.unwrap_err();

        assert!(matches!(error, SshError::NoHostKey(_)), "{error:?}");
        assert_eq!(
            error.to_string(),
            "The name service did not answer for server.example in time. Try again."
        );
    }

    /// Nobody has this name. So whoever is asked was found by the address of the gate.
    #[tokio::test]
    async fn the_checked_address_is_asked_and_not_the_name() {
        if !system_program("ssh-keyscan").is_file() {
            eprintln!("skipped, because there is no ssh-keyscan");
            return;
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let gate = Gate::with_lookup(Reach::Public, Vec::new(), move |host, port| {
            assert_eq!((host, port), ("server.example", 22));
            vec![(address, true)]
        });
        let login = Login::parse("me@server.example").unwrap();

        let mut connections = 0;
        // It ends each connection at once.
        let asked = async {
            loop {
                listener.accept().await.unwrap();
                connections += 1;
            }
        };
        let error = tokio::select! {
            answer = host_keys(&login, &gate) => answer.unwrap_err(),
            never = asked => never,
        };

        assert!(connections > 0);
        assert!(matches!(error, SshError::NoHostKey(_)), "{error:?}");
    }
}
