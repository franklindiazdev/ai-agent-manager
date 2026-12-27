//! Keys in the TPM: a socket that only gives answers, and a TPM in software that makes
//! keys. The TPM of this computer is never used.

mod common;

use std::fs::{self, Permissions};
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use std::thread::{self, JoinHandle};

use ai_agent_manager::ssh::Blobs;
use ai_agent_manager::ssh::tpm::{TpmError, make_key, sign};
use common::ssh::SwTpm;
use signature::Verifier;
use tempfile::TempDir;

const NO_TPM: &str = "This computer has no TPM that the app can find.";
const NO_SENSE: &str = "The TPM gave an answer that makes no sense.";
const OWNER_PASSWORD: &str = "The TPM has an owner password, so the app can't make keys in it.";

/// Gives these answers on the socket, one for each command, and then ends its side. The
/// thread returns how many commands have arrived.
fn serve(socket: &Path, answers: Vec<Vec<u8>>) -> JoinHandle<usize> {
    let listener = UnixListener::bind(socket).unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut answers = answers.into_iter();
        let mut arrived = 0;
        let mut header = [0; 10];
        while stream.read_exact(&mut header).is_ok() {
            arrived += 1;
            let size = u32::from_be_bytes(header[2..6].try_into().unwrap());
            stream.read_exact(&mut vec![0; size as usize - 10]).unwrap();
            let Some(answer) = answers.next() else {
                break;
            };
            stream.write_all(&answer).unwrap();
            if answers.len() == 0 {
                stream.shutdown(Shutdown::Write).unwrap();
            }
        }
        arrived
    })
}

/// An answer that is only a header with this code.
fn code(code: u32) -> Vec<u8> {
    [&[0x80, 1, 0, 0, 0, 10][..], &code.to_be_bytes()].concat()
}

/// A command for one handle, with an empty password.
fn command(code: u32, handle: u32, parameters: &[u8]) -> Vec<u8> {
    let session = [0, 0, 0, 9, 0x40, 0, 0, 9, 0, 0, 0, 0, 0];
    let size = 14 + session.len() + parameters.len();
    [
        &[0x80, 2][..],
        &(size as u32).to_be_bytes(),
        &code.to_be_bytes(),
        &handle.to_be_bytes(),
        &session,
        parameters,
    ]
    .concat()
}

#[test]
fn each_problem_has_its_sentence() {
    let tmp = TempDir::new().unwrap();
    let missing = tmp.path().join("missing");
    let closed = tmp.path().join("closed");
    fs::write(&closed, "").unwrap();
    fs::set_permissions(&closed, Permissions::from_mode(0o000)).unwrap();
    for (device, message) in [
        (Path::new(""), NO_TPM),
        (&missing, NO_TPM),
        (
            &closed,
            "The app can't open the TPM. Add your account to the group tss with \
             `sudo usermod -aG tss $USER` and restart the computer.",
        ),
    ] {
        let error = make_key(device).unwrap_err();
        assert_eq!(error.to_string(), message, "{device:?}");
    }

    for (name, answer, message) in [
        ("bad auth", code(0x9a2), OWNER_PASSWORD),
        ("auth fail", code(0x98e), OWNER_PASSWORD),
        (
            "lockout",
            code(0x921),
            "The TPM is locked after too many wrong passwords. Try again later.",
        ),
        (
            "a wrong value",
            code(0x2c4),
            "The TPM refused this with the code 0x2c4.",
        ),
        ("cut in the header", code(0)[..6].to_vec(), NO_SENSE),
        ("nothing after the header", code(0), NO_SENSE),
        (
            "larger than any",
            vec![0x80, 1, 0, 1, 0, 0, 0, 0, 0, 0],
            NO_SENSE,
        ),
    ] {
        let socket = tmp.path().join(name);
        let tpm = serve(&socket, vec![answer]);
        let error = make_key(&socket).unwrap_err();
        assert_eq!(error.to_string(), message, "{name}");
        assert_eq!(tpm.join().unwrap(), 1, "{name}");
    }
}

/// The path can be a wrong one. A command to the TPM would overwrite the start of a file.
#[test]
fn only_a_tpm_is_written_to() {
    let tmp = TempDir::new().unwrap();
    let [file, pipe, folder, missing] =
        ["file", "pipe", "folder", "missing"].map(|name| tmp.path().join(name));
    fs::write(&file, "a letter").unwrap();
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());
    fs::create_dir(&folder).unwrap();

    for path in [&file, &pipe, &folder] {
        let error = make_key(path).unwrap_err();
        assert_eq!(fs::read_to_string(&file).unwrap(), "a letter");
        let expected = format!(
            "{} is neither a device nor a socket, so it is not a TPM.",
            path.display()
        );
        assert_eq!(error.to_string(), expected);
    }

    assert_eq!(make_key(&missing).unwrap_err(), TpmError::NotFound);
    assert!(!missing.exists());

    // A device is asked. This one says nothing.
    let error = make_key(Path::new("/dev/null")).unwrap_err();
    assert_eq!(error.to_string(), NO_SENSE);
}

#[test]
fn a_busy_tpm_is_asked_again() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("busy");
    let tpm = serve(&socket, [0x922, 0x922, 0x921].map(code).into());
    assert_eq!(make_key(&socket).unwrap_err(), TpmError::Lockout);
    assert_eq!(tpm.join().unwrap(), 3);

    // Not for ever.
    let socket = tmp.path().join("always busy");
    let tpm = serve(&socket, vec![code(0x922); 21]);
    assert_eq!(make_key(&socket).unwrap_err(), TpmError::Refused(0x922));
    assert_eq!(tpm.join().unwrap(), 21);
}

#[test]
fn a_damaged_key_does_not_reach_the_tpm() {
    let blobs = Blobs {
        public: vec![1],
        private: vec![2],
    };
    // Without a TPM, the path would be the problem.
    let error = sign(Path::new(""), &blobs, b"data").unwrap_err();
    assert_eq!(
        error.to_string(),
        "The stored key is damaged. Delete it and make a new one."
    );
}

#[test]
#[ignore = "needs swtpm"]
fn a_key_signs_also_after_a_restart() {
    let mut tpm = SwTpm::start();
    let (key, blobs) = make_key(tpm.device()).unwrap();

    tpm.restart();

    let signature = sign(tpm.device(), &blobs, b"data").unwrap();
    key.verify(b"data", &signature).unwrap();
    assert!(key.verify(b"date", &signature).is_err());
    let algorithms = [key.algorithm(), signature.algorithm()];
    assert_eq!(
        algorithms.map(|algorithm| algorithm.to_string()),
        ["ecdsa-sha2-nistp256"; 2]
    );
}

#[test]
#[ignore = "needs swtpm"]
fn nothing_stays_in_the_tpm() {
    let tpm = SwTpm::start();
    // Without a resource manager it has room for three keys.
    for _ in 0..10 {
        let (key, blobs) = make_key(tpm.device()).unwrap();
        let signature = sign(tpm.device(), &blobs, b"data").unwrap();
        key.verify(b"data", &signature).unwrap();
    }
}

#[test]
#[ignore = "needs swtpm"]
fn a_key_of_another_tpm_is_named() {
    let (tpm, other) = (SwTpm::start(), SwTpm::start());
    let (_, blobs) = make_key(other.device()).unwrap();
    // More often than it has room for keys: nothing stays after a problem, too.
    for _ in 0..4 {
        let error = sign(tpm.device(), &blobs, b"data").unwrap_err();
        assert_eq!(error, TpmError::OtherTpm);
        assert_eq!(
            error.to_string(),
            "This key is from another TPM, or the TPM was cleared. Delete the key and make \
             a new one."
        );
    }

    // The own TPM after `TPM2_Clear`, which the lockout hierarchy may do.
    sign(other.device(), &blobs, b"data").unwrap();
    let answer = other.send(&command(0x126, 0x4000_000a, &[]));
    assert_eq!(answer[6..10], [0; 4]);
    let error = sign(other.device(), &blobs, b"data").unwrap_err();
    assert_eq!(error, TpmError::OtherTpm);
}

#[test]
#[ignore = "needs swtpm"]
fn an_owner_password_is_named() {
    let tpm = SwTpm::start();
    // `TPM2_HierarchyChangeAuth` of the owner.
    let answer = tpm.send(&command(0x129, 0x4000_0001, b"\0\x06secret"));
    assert_eq!(answer[6..10], [0; 4]);
    assert_eq!(make_key(tpm.device()).unwrap_err(), TpmError::OwnerPassword);
}
