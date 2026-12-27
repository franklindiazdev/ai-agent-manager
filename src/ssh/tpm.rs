//! Makes keys in the TPM and signs with them. The app speaks to the TPM itself, because the
//! usual libraries need C code.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::thread::sleep;
use std::time::Duration;

use sha2::{Digest, Sha256};
use ssh_key::encoding::{Encode, MpintRef};
use ssh_key::public::{EcdsaPublicKey, KeyData};
use ssh_key::{Algorithm, EcdsaCurve, Signature};
use tpm2_protocol::basic::{Tpm2b, TpmHandle};
use tpm2_protocol::constant::{MAX_PRIVATE_SIZE, TPM_MAX_COMMAND_SIZE};
use tpm2_protocol::data::{
    Tpm2bDigest, Tpm2bPrivate, Tpm2bPublic, TpmAlgId, TpmCc, TpmEccCurve, TpmRh, TpmSt, TpmaObject,
    TpmsAuthCommand, TpmsEccParms, TpmsEccPoint, TpmsSchemeHash, TpmtEccScheme, TpmtPublic,
    TpmtSigScheme, TpmtSymDefObject, TpmtTkHashcheck, TpmuAsymScheme, TpmuPublicId,
    TpmuPublicParms, TpmuSigScheme, TpmuSignature, TpmuSymKeyBits, TpmuSymMode,
};
use tpm2_protocol::frame::{
    TPM_HEADER_SIZE, TpmCreateCommand, TpmCreatePrimaryCommand, TpmFlushContextCommand, TpmFrame,
    TpmLoadCommand, TpmResponse, TpmSignCommand, TpmSignResponse, tpm_marshal_command,
};
use tpm2_protocol::{TpmUnmarshal, TpmWriter};

use super::Blobs;

/// For the parent: a key that only protects other keys, and never leaves the TPM. With
/// these attributes, each TPM makes the same one again as long as it is not cleared.
const PARENT_ATTRIBUTES: u32 = 0x0003_0472;
/// For the key of an agent: it only signs, and never leaves the TPM.
const KEY_ATTRIBUTES: u32 = 0x0004_0472;
const SHA256: TpmsSchemeHash = TpmsSchemeHash {
    hash_alg: TpmAlgId::Sha256,
};

/// The size of a number on P-256.
const NUMBER_BYTES: usize = 32;
const HEADER_BYTES: usize = TPM_HEADER_SIZE as usize;

/// The TPM is busy: `TPM_RC_RETRY`, `TPM_RC_YIELDED` and `TPM_RC_TESTING`.
const BUSY: [u32; 3] = [0x922, 0x908, 0x90a];
const BUSY_RETRIES: usize = 20;
const BUSY_PAUSE: Duration = Duration::from_millis(50);
const LOCKOUT: u32 = 0x921;

/// A TPM has room for only a few keys at once.
static IN_USE: Mutex<()> = Mutex::new(());

/// Why the TPM did not do something.
#[derive(Debug, PartialEq)]
pub enum TpmError {
    NotFound,
    NoPermission,
    OwnerPassword,
    Lockout,
    /// The TPM did not make this key, or it was cleared after that.
    OtherTpm,
    /// Any other code of the TPM.
    Refused(u32),
    /// A sentence about a problem that is not an answer of the TPM.
    Broken(String),
}

impl fmt::Display for TpmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotFound => "This computer has no TPM that the app can find.",
            Self::NoPermission => {
                "The app can't open the TPM. Add your account to the group tss with \
                 `sudo usermod -aG tss $USER` and restart the computer."
            }
            Self::OwnerPassword => {
                "The TPM has an owner password, so the app can't make keys in it."
            }
            Self::Lockout => "The TPM is locked after too many wrong passwords. Try again later.",
            Self::OtherTpm => {
                "This key is from another TPM, or the TPM was cleared. Delete the key and make \
                 a new one."
            }
            Self::Refused(code) => {
                return write!(f, "The TPM refused this with the code {code:#x}.");
            }
            Self::Broken(problem) => problem,
        })
    }
}

impl std::error::Error for TpmError {}

/// Makes a key for an agent. Its secret part leaves the TPM only encrypted.
///
/// This blocks, and waits for others that use the TPM. Not for an async thread.
pub fn make_key(device: &Path) -> Result<(KeyData, Blobs), TpmError> {
    let in_public = template(
        KEY_ATTRIBUTES,
        TpmtSymDefObject::default(),
        TpmtEccScheme {
            scheme: TpmAlgId::Ecdsa,
            details: TpmuAsymScheme::Hash(SHA256),
        },
        TpmsEccPoint::default(),
    );
    with_parent(device, |tpm, parent| {
        let answer = tpm.run(&TpmCreateCommand {
            handles: [parent],
            in_sensitive: Default::default(),
            in_public: in_public.clone(),
            outside_info: Default::default(),
            creation_pcr: Default::default(),
        })?;
        let (parameters, _) = TpmResponse::cast(&answer)
            .and_then(|answer| answer.parameters_and_auth(TpmCc::Create))
            .map_err(no_sense)?;
        let (private, rest) =
            Tpm2b::<MAX_PRIVATE_SIZE>::cast_prefix(parameters).map_err(no_sense)?;
        let (public, _) = Tpm2b::<TPM_MAX_COMMAND_SIZE>::cast_prefix(rest).map_err(no_sense)?;
        let blobs = Blobs {
            public: public.as_bytes().to_vec(),
            private: private.as_bytes().to_vec(),
        };
        let (public, _) = Tpm2bPublic::unmarshal(&blobs.public).map_err(no_sense)?;
        // Only the point is for the TPM to choose. What the key may be used for, and that it
        // never leaves the TPM, is in the rest.
        let expected = TpmtPublic {
            unique: public.inner.unique.clone(),
            ..in_public.inner
        };
        if public.inner != expected {
            return Err(no_sense(()));
        }
        let TpmuPublicId::Ecc(point) = public.inner.unique else {
            return Err(no_sense(()));
        };
        Ok((public_key(&point.x, &point.y)?, blobs))
    })
}

/// Signs `data` with a key of `make_key`.
///
/// This blocks, and waits for others that use the TPM. Not for an async thread.
pub fn sign(device: &Path, blobs: &Blobs, data: &[u8]) -> Result<Signature, TpmError> {
    let in_private: Tpm2bPrivate = whole(&blobs.private)?;
    let in_public: Tpm2bPublic = whole(&blobs.public)?;
    let digest = Tpm2bDigest::try_from(&Sha256::digest(data)[..]).map_err(no_sense)?;
    with_parent(device, |tpm, parent| {
        let answer = tpm.run(&TpmLoadCommand {
            handles: [parent],
            in_private,
            in_public,
        })?;
        let key = new_handle(&answer)?;
        tpm.with(key, |tpm| {
            let answer = tpm.run(&TpmSignCommand {
                handles: [key],
                digest,
                in_scheme: TpmtSigScheme {
                    scheme: TpmAlgId::Ecdsa,
                    details: TpmuSigScheme::Hash(SHA256),
                },
                // Only a key that is restricted needs a proof of where the hash is from.
                validation: TpmtTkHashcheck {
                    tag: TpmSt::HashCheck,
                    hierarchy: TpmRh::Null,
                    digest: Default::default(),
                },
            })?;
            let answer: TpmSignResponse = TpmResponse::cast(&answer)
                .and_then(TpmResponse::unmarshal)
                .map_err(no_sense)?;
            match answer.signature.signature {
                TpmuSignature::Ecdsa(made) if made.hash == TpmAlgId::Sha256 => {
                    signature(&made.signature_r, &made.signature_s)
                }
                _ => Err(no_sense(())),
            }
        })
    })
}

/// What a new key on P-256 has to be like.
fn template(
    attributes: u32,
    symmetric: TpmtSymDefObject,
    scheme: TpmtEccScheme,
    unique: TpmsEccPoint,
) -> Tpm2bPublic {
    Tpm2bPublic {
        inner: TpmtPublic {
            object_type: TpmAlgId::Ecc,
            name_alg: TpmAlgId::Sha256,
            object_attributes: TpmaObject::from_bits_truncate(attributes),
            auth_policy: Default::default(),
            parameters: TpmuPublicParms::Ecc(TpmsEccParms {
                symmetric,
                scheme,
                curve_id: TpmEccCurve::NistP256,
                kdf: Default::default(),
            }),
            unique: TpmuPublicId::Ecc(unique),
        },
    }
}

/// A part of a key as it is stored.
fn whole<T: TpmUnmarshal>(blob: &[u8]) -> Result<T, TpmError> {
    match T::unmarshal(blob) {
        Ok((part, [])) => Ok(part),
        _ => Err(TpmError::Broken(
            "The stored key is damaged. Delete it and make a new one.".to_owned(),
        )),
    }
}

/// The key with this point. A TPM can leave out the zeros at the start of a number.
fn public_key(x: &[u8], y: &[u8]) -> Result<KeyData, TpmError> {
    // How SEC 1 begins a point with both of its numbers.
    let mut point = vec![4];
    for number in [x, y] {
        let zeros = NUMBER_BYTES.checked_sub(number.len());
        point.resize(point.len() + zeros.ok_or_else(|| no_sense(()))?, 0);
        point.extend(number);
    }
    let key = EcdsaPublicKey::from_sec1_bytes(&point).map_err(no_sense)?;
    Ok(KeyData::Ecdsa(key))
}

/// The signature as SSH writes it, whose numbers have no zeros at the start.
fn signature(r: &[u8], s: &[u8]) -> Result<Signature, TpmError> {
    let mut data = Vec::new();
    for number in [r, s] {
        let number = MpintRef::from_bytes(number).map_err(no_sense)?;
        number.encode(&mut data).map_err(no_sense)?;
    }
    let algorithm = Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP256,
    };
    Signature::new(algorithm, data).map_err(no_sense)
}

/// The handle of what a command has put in the TPM.
fn new_handle(answer: &[u8]) -> Result<TpmHandle, TpmError> {
    let handle = answer[HEADER_BYTES..].first_chunk();
    let handle = handle.ok_or_else(|| no_sense(()))?;
    Ok(TpmHandle::from_be_bytes(*handle))
}

/// Opens the TPM and does something with the parent of all keys.
fn with_parent<T>(
    device: &Path,
    work: impl FnOnce(&mut Tpm, TpmHandle) -> Result<T, TpmError>,
) -> Result<T, TpmError> {
    let _in_use = IN_USE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut tpm = Tpm::open(device)?;
    let zeros = [0; NUMBER_BYTES];
    let zeros = zeros[..].try_into().map_err(no_sense)?;
    let answer = tpm.run(&TpmCreatePrimaryCommand {
        handles: [TpmRh::Owner.value().into()],
        in_sensitive: Default::default(),
        in_public: template(
            PARENT_ATTRIBUTES,
            TpmtSymDefObject {
                algorithm: TpmAlgId::Aes,
                key_bits: TpmuSymKeyBits::Aes(128.into()),
                mode: TpmuSymMode::Aes(TpmAlgId::Cfb),
            },
            TpmtEccScheme::default(),
            TpmsEccPoint { x: zeros, y: zeros },
        ),
        outside_info: Default::default(),
        creation_pcr: Default::default(),
    })?;
    let parent = new_handle(&answer)?;
    tpm.with(parent, |tpm| work(tpm, parent))
}

/// A connection with the TPM.
struct Tpm {
    device: File,
}

impl Tpm {
    fn open(path: &Path) -> Result<Tpm, TpmError> {
        let open = || match fs::metadata(path)?.file_type().is_socket() {
            true => Ok(OwnedFd::from(UnixStream::connect(path)?).into()),
            // This makes no file. With both rights, it does not wait for the other end of a
            // pipe either.
            false => File::options().read(true).write(true).open(path),
        };
        let not_a_tpm = || {
            TpmError::Broken(format!(
                "{} is neither a device nor a socket, so it is not a TPM.",
                path.display()
            ))
        };
        let device: File = open().map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => TpmError::NotFound,
            io::ErrorKind::PermissionDenied => TpmError::NoPermission,
            io::ErrorKind::IsADirectory => not_a_tpm(),
            _ => no_contact(error),
        })?;
        // Asked of what is open, because another thing can be at the path by now. In a file, a
        // command would overwrite the start.
        let kind = device.metadata().map_err(no_contact)?.file_type();
        if !kind.is_char_device() && !kind.is_socket() {
            return Err(not_a_tpm());
        }
        Ok(Tpm { device })
    }

    /// Does something with what has this handle, and then takes it out of the TPM.
    fn with<T>(
        &mut self,
        handle: TpmHandle,
        work: impl FnOnce(&mut Tpm) -> Result<T, TpmError>,
    ) -> Result<T, TpmError> {
        let done = work(self);
        let flush = TpmFlushContextCommand {
            handles: [],
            flush_handle: handle,
        };
        // What was done is good also if this fails.
        let _ = self.ask(&flush, TpmSt::NoSessions, &[]);
        done
    }

    /// The answer to a command that needs a password, which is empty.
    fn run(&mut self, command: &impl TpmFrame) -> Result<Vec<u8>, TpmError> {
        let password = TpmsAuthCommand {
            session_handle: TpmRh::Pw.value().into(),
            nonce: Default::default(),
            session_attributes: Default::default(),
            hmac: Default::default(),
        };
        self.ask(command, TpmSt::Sessions, &[password])
    }

    /// The whole answer to a command that the TPM has done.
    fn ask(
        &mut self,
        command: &impl TpmFrame,
        tag: TpmSt,
        sessions: &[TpmsAuthCommand],
    ) -> Result<Vec<u8>, TpmError> {
        let mut buffer = [0; TPM_MAX_COMMAND_SIZE];
        let mut writer = TpmWriter::new(&mut buffer);
        tpm_marshal_command(command, tag, sessions, &mut writer).map_err(|error| {
            TpmError::Broken(format!("The app can't write to the TPM: {error}."))
        })?;
        let mut retries = 0;
        loop {
            let answer = self.exchange(writer.as_bytes())?;
            // The library does not know all codes.
            let code = number_at(&answer, 6);
            if code == 0 {
                return Ok(answer);
            }
            if !BUSY.contains(&code) || retries == BUSY_RETRIES {
                return Err(refusal(command.cc(), code));
            }
            retries += 1;
            sleep(BUSY_PAUSE);
        }
    }

    /// Writes a command and reads the answer, which has at least a header.
    fn exchange(&mut self, command: &[u8]) -> Result<Vec<u8>, TpmError> {
        // A device takes only whole commands.
        self.device.write_all(command).map_err(no_contact)?;
        let mut answer = vec![0; TPM_MAX_COMMAND_SIZE];
        let mut arrived = 0;
        loop {
            match self.device.read(&mut answer[arrived..]) {
                Ok(0) => return Err(no_sense(())),
                Ok(count) => arrived += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(no_contact(error)),
            }
            if arrived < HEADER_BYTES {
                continue;
            }
            let size = number_at(&answer, 2) as usize;
            if !(arrived..=answer.len()).contains(&size) {
                return Err(no_sense(()));
            }
            if size == arrived {
                answer.truncate(size);
                return Ok(answer);
            }
        }
    }
}

/// A number in the header of an answer.
fn number_at(answer: &[u8], start: usize) -> u32 {
    let bytes = [0, 1, 2, 3].map(|index| answer[start + index]);
    u32::from_be_bytes(bytes)
}

/// What a code means as the answer to this command.
fn refusal(command: TpmCc, code: u32) -> TpmError {
    // Such a code also says which handle, session or parameter it is about.
    let about_a_part = (code & 0x80 != 0).then_some(code & 0xbf);
    match (command, about_a_part) {
        // `TPM_RC_BAD_AUTH` and `TPM_RC_AUTH_FAIL`.
        (TpmCc::CreatePrimary, Some(0xa2 | 0x8e)) => TpmError::OwnerPassword,
        // `TPM_RC_INTEGRITY`.
        (TpmCc::Load, Some(0x9f)) => TpmError::OtherTpm,
        _ if code == LOCKOUT => TpmError::Lockout,
        _ => TpmError::Refused(code),
    }
}

fn no_contact(error: io::Error) -> TpmError {
    TpmError::Broken(format!("The app has no contact with the TPM: {error}."))
}

/// For an answer that is not understood, whatever exactly is wrong with it.
fn no_sense<E>(_: E) -> TpmError {
    TpmError::Broken("The TPM gave an answer that makes no sense.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A number that begins with a zero, with and without it.
    const LONG: [u8; 32] = {
        let mut number = [7; 32];
        number[0] = 0;
        number
    };
    const SHORT: [u8; 31] = [7; 31];
    const OTHER: [u8; 32] = [9; 32];

    #[test]
    fn short_numbers_are_filled_up() {
        for (short, long) in [
            ((&SHORT[..], &OTHER[..]), (&LONG[..], &OTHER[..])),
            ((&OTHER, &SHORT), (&OTHER, &LONG)),
        ] {
            let key = public_key(short.0, short.1).unwrap();
            assert_eq!(key, public_key(long.0, long.1).unwrap());
            let KeyData::Ecdsa(key) = key else {
                panic!("{key:?}");
            };
            assert_eq!(key.as_sec1_bytes(), [&[4], long.0, long.1].concat());
        }
        for (x, y) in [(&[7; 33][..], &OTHER[..]), (&OTHER, &[7; 33])] {
            assert!(matches!(public_key(x, y), Err(TpmError::Broken(_))));
        }
    }

    #[test]
    fn a_signature_has_no_zeros_at_the_start_of_a_number() {
        let expected = [&[0, 0, 0, 31][..], &SHORT, &[0, 0, 0, 32], &OTHER].concat();
        for r in [&SHORT[..], &LONG] {
            assert_eq!(signature(r, &OTHER).unwrap().as_bytes(), expected);
        }
        // Without a zero, SSH would take it for a negative number.
        let high = signature(&[0x80; 32], &OTHER).unwrap();
        assert_eq!(high.as_bytes()[..5], [0, 0, 0, 33, 0]);
        assert!(matches!(
            signature(&[7; 33], &OTHER),
            Err(TpmError::Broken(_))
        ));
    }
}
