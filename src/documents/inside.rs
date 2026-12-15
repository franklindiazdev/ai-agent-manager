//! The part inside the sandbox, `ai-agent-manager document-read`: runs the converter, and
//! says in one sentence why there is no text. It may take the memory that it needs.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use super::{CANNOT_BE_READ, Format, HAS_PASSWORD, MAX_CHARS};

/// No character has more bytes, so whoever has read more of them has enough.
const MAX_BYTES: u64 = 4 * MAX_CHARS as u64;

/// The line of `pdftotext` for a password.
const WRONG_PASSWORD: &str = "Command Line Error: Incorrect password";

/// What `document-read` is asked for, as JSON in a file.
#[derive(Deserialize, Serialize)]
pub(crate) struct Request {
    pub(crate) format: Format,
    pub(crate) converter: PathBuf,
}

/// Runs `document-read`, and returns what the converter has printed. If the converter ends
/// with an error, that is one of the two sentences that the app knows. Every other error
/// says nothing about the document.
///
/// Only for a program that ends soon after: a converter that prints more than the app
/// keeps goes on until then.
pub fn run(request: &Path) -> anyhow::Result<Vec<u8>> {
    let request = fs::read(request).context("the request cannot be read")?;
    let Request { format, converter } = serde_json::from_slice(&request)?;
    let mut command = Command::new(converter);
    match format {
        Format::Pdf => command
            .args(["-layout", "-enc", "UTF-8", &format.path()])
            .arg("-"),
        // Without the settings of a user or of the environment.
        _ => command.args(["-I", "-m", "markitdown", &format.path()]),
    };
    let mut converter = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("the converter cannot be started")?;
    let output = converter.stdout.take().context("no output")?;
    let mut errors = converter.stderr.take().context("no errors")?;
    // At the same time, because a converter waits when nobody reads one of them.
    let errors = thread::spawn(move || {
        let mut said = Vec::new();
        let _ = errors.read_to_end(&mut said);
        said
    });

    let mut text = Vec::new();
    output.take(MAX_BYTES + 1).read_to_end(&mut text)?;
    if text.len() as u64 > MAX_BYTES || converter.wait()?.success() {
        return Ok(text);
    }
    let said = errors.join().unwrap_or_default();
    bail!(reason(format, &String::from_utf8_lossy(&said)))
}

/// Why there is no text. What the converter has said on stderr can have names from the
/// document in it, so only a whole line counts.
fn reason(format: Format, said: &str) -> &'static str {
    match format {
        Format::Pdf if said.lines().any(|line| line == WRONG_PASSWORD) => HAS_PASSWORD,
        _ => CANNOT_BE_READ,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_line_of_pdftotext_is_about_a_password() {
        let after_a_warning = format!("Syntax Warning: x\n{WRONG_PASSWORD}\n");
        assert_eq!(reason(Format::Pdf, &after_a_warning), HAS_PASSWORD);
        for quoted in [
            "Syntax Error: Unknown operator 'Incorrect password'",
            "Syntax Error: Command Line Error: Incorrect password",
        ] {
            assert_eq!(reason(Format::Pdf, quoted), CANNOT_BE_READ);
        }
        assert_eq!(reason(Format::Word, WRONG_PASSWORD), CANNOT_BE_READ);
    }
}
