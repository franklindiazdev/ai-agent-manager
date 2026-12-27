//! Turns documents into text for agents, with programs that the operator has installed.
//!
//! A document comes from strangers, and it may be able to take over the program that reads
//! it. So this happens in a sandbox like that of a page, but without any network. Nothing
//! is there but the document and the program. What comes out is a text and never more than
//! that: why there is none, the app says in its own words.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::CancellationToken;

use crate::access::way;
use crate::commands::{self, Finished, Job, Limit, MAX_READER_MEMORY, NoCommands, Program};
use crate::config::Config;
use crate::run_folder::contents;
use crate::sandbox::system_program;
use crate::words;

mod inside;

pub(crate) use inside::Request;
pub use inside::run;

/// The most characters of a text. The rest is cut off.
pub(crate) const MAX_CHARS: usize = 5_000_000;
const TIME_LIMIT: Duration = Duration::from_secs(120);

const HAS_PASSWORD: &str = "This PDF has a password.";
const CANNOT_BE_READ: &str = "This document cannot be read. It may be damaged.";
const NO_MEMORY: &str = "This document was not turned into text, because the memory of the \
                         computer ran out. Try again when it has less to do.";

/// Where MarkItDown may be in the home of the operator. No agent can have a folder there,
/// because what begins with a dot is closed to them, see `access`.
const MARKITDOWN: [&str; 2] = [
    ".local/share/markitdown",
    ".local/share/pipx/venvs/markitdown",
];
/// Where the links to a Python of the system can be. The sandbox has them all, and only root
/// can change them. The first one is a link itself.
const SYSTEM: [&str; 3] = ["/bin", "/usr", "/etc/alternatives"];
const NO_PDFTOTEXT: &str = "PDF files need pdftotext, which is not installed. Install it with: \
                            sudo apt install poppler-utils";
/// With the Python of the system, because another one is not in the sandbox.
const INSTALL_MARKITDOWN: &str = "/usr/bin/python3 -m venv ~/.local/share/markitdown && \
                                  ~/.local/share/markitdown/bin/pip install \
                                  'markitdown[docx,pptx,xlsx,xls]==0.1.10'";

/// The kinds of documents, with the names that files have for them.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Format {
    Pdf,
    Word,
    Excel,
    OldExcel,
    #[serde(rename = "powerpoint")]
    PowerPoint,
    Epub,
}

impl Format {
    const ALL: [Format; 6] = [
        Format::Pdf,
        Format::Word,
        Format::Excel,
        Format::OldExcel,
        Format::PowerPoint,
        Format::Epub,
    ];

    /// The Python packages that MarkItDown needs for it. Most of them are only there if they
    /// were asked for.
    fn packages(self) -> &'static [&'static str] {
        match self {
            // It could read one, but it mixes the rows of tables, and nobody would notice.
            Format::Pdf => &[],
            Format::Word => &["mammoth", "lxml"],
            Format::Excel => &["openpyxl", "pandas"],
            Format::OldExcel => &["xlrd", "pandas"],
            Format::PowerPoint => &["pptx"],
            Format::Epub => &["defusedxml"],
        }
    }

    /// Where the document is in the sandbox. MarkItDown looks at the ending. The name that
    /// the file really has could say something about it to everyone on this computer.
    pub(crate) fn path(self) -> String {
        let ending = match self {
            Format::Pdf => "pdf",
            Format::Word => "docx",
            Format::Excel => "xlsx",
            Format::OldExcel => "xls",
            Format::PowerPoint => "pptx",
            Format::Epub => "epub",
        };
        format!("/run/document/document.{ending}")
    }
}

/// What has become of a document. It would be the same the next time.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Text {
        text: String,
        /// Whether it was longer.
        cut: bool,
    },
    /// Such as a scan.
    Empty,
    /// A sentence for the agent and the operator.
    Failed(String),
}

/// Why a document was not converted. This does not only depend on the document, and it may
/// be over the next time. Everything but `Stopped` has a sentence for the agent and the
/// operator.
#[derive(Debug, PartialEq)]
pub enum NotNow {
    /// What is missing, and how to install it.
    NoProgram(String),
    /// Why there is no sandbox on this computer.
    NoSandbox(String),
    /// Its time was up. How long it takes depends on what else the computer does.
    TooSlow(String),
    /// Memory ran out on the computer, and not only for the converter.
    NoMemory(String),
    Stopped,
}

/// What a conversion may use. The app itself uses only the default. Tests have less.
pub struct Limits {
    pub time: Duration,
    /// In bytes.
    pub memory: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            time: TIME_LIMIT,
            memory: commands::Limits::default().memory.min(MAX_READER_MEMORY),
        }
    }
}

/// The right to convert a document. There is only one in the whole app.
pub struct Turn(#[allow(dead_code)] OwnedSemaphorePermit);

/// Waits until nobody else converts a document. What was true about one before can have
/// changed by then: somebody may have converted the same one.
pub async fn turn(no_commands: &NoCommands) -> Turn {
    let turn = no_commands.converting.clone().acquire_owned().await;
    Turn(turn.expect("nobody closes this semaphore"))
}

/// Turns an open document into text, from its beginning. If its file is replaced
/// meanwhile, that changes nothing.
///
/// Never for a file that is secret.
pub async fn convert(
    config: &Config,
    no_commands: &NoCommands,
    _turn: &Turn,
    document: &File,
    format: Format,
    limits: &Limits,
    stop: &CancellationToken,
) -> anyhow::Result<Result<Outcome, NotNow>> {
    if let Some(reason) = no_commands.reason_for_documents() {
        return Ok(Err(NotNow::NoSandbox(reason)));
    }
    let converter = match Converter::find(config, format) {
        Ok(converter) => converter,
        Err(problem) => return Ok(Err(NotNow::NoProgram(problem))),
    };
    let job = Job {
        agent_id: String::new(),
        program: Program::Document {
            // Opened once more, because a copy would go on where somebody has read to.
            document: File::open(contents(document)).context("cannot open a document")?,
            format,
            converter,
        },
        folders: Vec::new(),
        view: None,
        gate: None,
        ssh: None,
        time_limit: limits.time,
        limits: commands::Limits {
            memory: limits.memory,
            ..commands::Limits::default()
        },
    };
    let finished = commands::run(config, job, stop)
        .await
        .context("cannot convert a document")?;
    if finished.stopped {
        return Ok(Err(NotNow::Stopped));
    }
    outcome(finished, limits)
}

/// What the end of a conversion says. The converter may have been taken over. So its output
/// is a text or nothing, and never a sentence of the app, also not for the log.
fn outcome(finished: Finished, limits: &Limits) -> anyhow::Result<Result<Outcome, NotNow>> {
    let took_more = |than: &str| format!("Turning this document into text took more than {than}.");
    Ok(match (finished.limit, finished.exit_code) {
        (Some(Limit::Time(time)), _) => {
            // Until then, an agent gets this answer again, see `Queues`.
            let help = "A smaller document can help, or another try in an hour or later.";
            let sentence = format!("{} {help}", took_more(&words::time(time)));
            Err(NotNow::TooSlow(sentence))
        }
        (Some(Limit::Memory), _) if finished.computer_was_full => {
            Err(NotNow::NoMemory(NO_MEMORY.to_owned()))
        }
        (Some(Limit::Memory), _) => {
            let most = format!("{} of memory", size(limits.memory));
            Ok(Outcome::Failed(took_more(&most)))
        }
        (None, Some(0)) => {
            let mut text = finished.output;
            if let Some(left_out) = &finished.left_out {
                text.truncate(left_out.note.start);
            }
            Ok(match has_text(&text) {
                true => Outcome::Text {
                    text,
                    cut: finished.left_out.is_some(),
                },
                false => Outcome::Empty,
            })
        }
        (_, Some(code)) => match finished.output.trim_end() {
            sentence @ (HAS_PASSWORD | CANNOT_BE_READ) => Ok(Outcome::Failed(sentence.to_owned())),
            _ => bail!("the conversion of a document has failed with exit code {code}"),
        },
        (_, None) => bail!("the conversion of a document was ended by something else"),
    })
}

/// Whether there is more than white space, page breaks and the numbers of slides.
fn has_text(text: &str) -> bool {
    let is_number_of_slide = |line: &str| {
        let line = line.strip_prefix("<!-- Slide number: ");
        let number = line.and_then(|line| line.strip_suffix(" -->"));
        number.is_some_and(|number| number.bytes().all(|byte| byte.is_ascii_digit()))
    };
    let mut lines = text.lines().map(str::trim);
    lines.any(|line| !line.is_empty() && !is_number_of_slide(line))
}

/// Such as `2 GB`, or `100 MB` if it is less than one.
fn size(bytes: u64) -> String {
    match bytes >> 20 {
        megabytes @ ..1024 => format!("{megabytes} MB"),
        megabytes => format!("{:.1} GB", megabytes as f64 / 1024.0).replace(".0", ""),
    }
}

/// A program of this computer that turns documents into text.
pub struct Converter {
    pub program: PathBuf,
    /// What the sandbox needs for it besides `/usr`.
    pub folder: Option<PathBuf>,
}

impl Converter {
    /// Looks each time, because one may be installed while the app runs. An error says
    /// what is missing and how to install it.
    fn find(config: &Config, format: Format) -> Result<Converter, String> {
        match format {
            Format::Pdf => Converter::pdftotext(),
            _ => Converter::markitdown(config, format),
        }
    }

    fn pdftotext() -> Result<Converter, String> {
        let program = system_program("pdftotext");
        match program.is_file() {
            true => Ok(Converter {
                program,
                folder: None,
            }),
            false => Err(NO_PDFTOTEXT.to_owned()),
        }
    }

    /// Everything has to be really in its folder, or in the system. An agent may be able to
    /// write anywhere else, and could change what others read. It is also all that the
    /// sandbox has. And every problem has to be found here: later, nobody could tell it from
    /// one of the document.
    fn markitdown(config: &Config, format: Format) -> Result<Converter, String> {
        let mut folders = MARKITDOWN.iter().map(|place| config.home_dir.join(place));
        let Some(folder) = folders.find(|folder| has_markitdown(folder)) else {
            return Err(format!(
                "Word, Excel, PowerPoint and EPUB files need MarkItDown, which is not installed. \
                 Install it with: {INSTALL_MARKITDOWN}"
            ));
        };
        let shown = |path: &Path| {
            let in_home = path.strip_prefix(&config.home_dir).unwrap_or(path);
            format!("~/{}", in_home.display())
        };
        let start = format!("MarkItDown in {} cannot be used, because", shown(&folder));
        if let [link, _, ..] = &way(&folder)[..] {
            return Err(format!(
                "{start} {} is a link. It needs a real folder there. If it is not in that one, \
                 install it with: {INSTALL_MARKITDOWN}",
                shown(link)
            ));
        }
        let program = folder.join("bin/python");
        match problem(&folder, &program, format) {
            None => Ok(Converter {
                program,
                folder: Some(folder),
            }),
            Some(problem) => Err(format!(
                "{start} {problem}. Remove that folder, and install it with: {INSTALL_MARKITDOWN}"
            )),
        }
    }
}

/// Whether this is a virtual environment with MarkItDown, usable or not.
fn has_markitdown(folder: &Path) -> bool {
    let has_python = folder.join("bin/python").symlink_metadata().is_ok();
    has_python && !packages_with_markitdown(folder).is_empty()
}

/// Why MarkItDown in this folder does not work for documents of this kind, if so.
fn problem(folder: &Path, program: &Path, format: Format) -> Option<&'static str> {
    let way = way(program);
    let is_allowed = |place: &PathBuf| {
        place.starts_with(folder) || SYSTEM.iter().any(|system| place.starts_with(system))
    };
    if !way.iter().all(is_allowed) {
        return Some("the way to its Python leads out of that folder and of the system");
    }
    let python = way.last().filter(|python| python.is_file());
    let Some(python) = python else {
        return Some("its Python is not there any more");
    };
    // Such as `python3.12`, which only looks for packages in a folder with this name. A copy
    // in the environment has no version in its name, and does not change either.
    let version = python.file_name();
    let version = version.filter(|name| name.as_encoded_bytes().starts_with(b"python3."));
    let mut packages = packages_with_markitdown(folder).into_iter();
    let packages = packages.find(|packages| {
        let made_for = packages.parent().and_then(Path::file_name);
        version.is_none() || version == made_for
    });
    let Some(packages) = packages else {
        return Some("it was made for another version of Python");
    };
    let mut needed = ["markitdown"].iter().chain(format.packages());
    let is_whole = needed.all(|package| has_package(&packages, package));
    (!is_whole).then_some("a part of it is missing")
}

/// The folders in which a virtual environment has MarkItDown. There is one for each version
/// of Python.
fn packages_with_markitdown(folder: &Path) -> Vec<PathBuf> {
    let versions = fs::read_dir(folder.join("lib")).into_iter().flatten();
    versions
        .flatten()
        .map(|version| version.path().join("site-packages"))
        .filter(|packages| packages.join("markitdown").is_dir())
        .collect()
}

/// Whether the package is there itself, and not only a link to it.
fn has_package(packages: &Path, name: &str) -> bool {
    let file = packages.join(name).join("__init__.py");
    fs::canonicalize(&file).is_ok_and(|real| real == file)
}

/// A program that is not there, or does not work, for the page.
#[derive(Debug, Serialize)]
pub struct Missing {
    /// The documents that agents cannot read because of it.
    pub kinds: Vec<Format>,
    /// What is missing, and how to install it.
    pub problem: String,
}

pub fn missing_programs(config: &Config) -> Vec<Missing> {
    let mut missing: Vec<Missing> = Vec::new();
    for format in Format::ALL {
        let Err(problem) = Converter::find(config, format) else {
            continue;
        };
        match missing.iter_mut().find(|other| other.problem == problem) {
            Some(same) => same.kinds.push(format),
            None => missing.push(Missing {
                kinds: vec![format],
                problem,
            }),
        }
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_is_named_with_its_size() {
        const GIGABYTE: u64 = 1 << 30;
        let limits = Limits {
            memory: 2 * GIGABYTE,
            ..Limits::default()
        };
        let end = |limit, computer_was_full| {
            let finished = Finished {
                limit: Some(limit),
                computer_was_full,
                // What was there until then does not count.
                exit_code: Some(0),
                output: "half of it".to_owned(),
                ..Finished::default()
            };
            outcome(finished, &limits).unwrap()
        };

        let too_slow = "Turning this document into text took more than 2 minutes. A smaller \
                        document can help, or another try in an hour or later.";
        let expected = Err(NotNow::TooSlow(too_slow.to_owned()));
        assert_eq!(end(Limit::Time(limits.time), false), expected);
        let too_much = "Turning this document into text took more than 2 GB of memory.";
        let expected = Ok(Outcome::Failed(too_much.to_owned()));
        assert_eq!(end(Limit::Memory, false), expected);
        // Because of another program, so it says nothing about the document.
        let expected = Err(NotNow::NoMemory(NO_MEMORY.to_owned()));
        assert_eq!(end(Limit::Memory, true), expected);

        // On a small computer it is less.
        for (bytes, expected) in [
            (GIGABYTE - 1, "1023 MB"),
            (GIGABYTE, "1 GB"),
            (3 * GIGABYTE / 2, "1.5 GB"),
        ] {
            assert_eq!(size(bytes), expected);
        }
        assert!(Limits::default().memory <= 2 * GIGABYTE);
    }

    /// Somebody else has ended it. The next time, there may be a text.
    #[test]
    fn an_end_from_outside_is_not_about_the_document() {
        let finished = Finished {
            output: "half of it".to_owned(),
            ..Finished::default()
        };
        assert!(outcome(finished, &Limits::default()).is_err());
    }
}
