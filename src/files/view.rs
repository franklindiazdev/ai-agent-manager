//! What a command finds in `/run/files`: a folder for each section, in which every content
//! has the name of its file. The sandbox shows them read-only.
//!
//! The contents are the real ones under a second name, so this takes no space and no time.
//! Who could write to one would change the file itself. So the command never gets the
//! folder but through a mount that cannot be written to.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder};
use std::io::{self, ErrorKind};
use std::mem;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use anyhow::Context;
use icu_normalizer::ComposingNormalizerBorrowed;
use rusqlite::Connection;
use uuid::Uuid;

use super::contents::Contents;
use super::{IN_SECTION, MAX_NAME_BYTES, name_key};
use crate::api::App;
use crate::config::Config;
use crate::run_folder;
use crate::section::Section;

/// Where a command finds the sections.
pub(crate) const INSIDE: &str = "/run/files";
/// The folder of each section, there and in a view.
pub(crate) const OWN: &str = "own";
pub(crate) const GENERAL: &str = "general";
/// The folder with the views, next to the contents. A second name is only possible on the
/// same disk.
const VIEWS: &str = "views";

/// The files of an agent and of General for one command, as they are when this is made.
/// Dropping it removes the folder, but if a runtime is there, only a moment later.
pub struct View {
    path: PathBuf,
}

impl View {
    pub async fn create(app: &App, agent_id: &str) -> anyhow::Result<View> {
        let contents = Contents::of(&app.config);
        let agent_id = agent_id.to_owned();
        let own = Section::Agent(agent_id.clone());
        // In one call, so that nobody marks a file as secret after it was found and before
        // it has its second name.
        let create = move |c: &mut Connection| {
            let path = contents.folder().join(VIEWS);
            // Begins with whose it is, for `forget`.
            let path = path.join(format!("{agent_id}-{}", Uuid::new_v4().simple()));
            // From here on, a failure removes it.
            let view = View { path };
            let mut left_out = Vec::new();
            for section in [&own, &Section::General] {
                let folder = view.path.join(folder_of(section));
                DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&folder)
                    .with_context(|| format!("cannot create {}", folder.display()))?;
                left_out.extend(fill(c, &contents, section, &folder)?);
            }
            if let [reason, ..] = &left_out[..] {
                let count = left_out.len();
                eprintln!("cannot show {count} files to a command: {reason}");
            }
            Ok(view)
        };
        app.db.call(create).await
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Removes what an earlier run of the app has left. Only before there are commands.
    pub fn remove_leftovers(config: &Config) -> anyhow::Result<()> {
        let views = Contents::of(config).folder().join(VIEWS);
        run_folder::remove(&views).with_context(|| format!("cannot remove {}", views.display()))
    }
}

impl Drop for View {
    fn drop(&mut self) {
        run_folder::remove_later(mem::take(&mut self.path));
    }
}

/// Gives the contents of a section their names in this folder. Without those that are
/// secret and those that are missing. Returns why others are not there, which must not keep
/// the command from starting.
fn fill(
    c: &Connection,
    contents: &Contents,
    section: &Section,
    folder: &Path,
) -> anyhow::Result<Vec<io::Error>> {
    let sql = format!("SELECT name, content_id FROM files WHERE {IN_SECTION} AND secret = 0");
    let mut files = c.prepare_cached(&sql)?;
    let mut files = files.query([section.agent_id()])?;
    let mut left_out = Vec::new();
    while let Some(file) = files.next()? {
        let (name, content_id): (String, String) = (file.get(0)?, file.get(1)?);
        match fs::hard_link(contents.path(&content_id), folder.join(name_inside(&name))) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                left_out.push(error);
            }
            _ => {}
        }
    }
    Ok(left_out)
}

/// The name that a file has there, with each accent in the form that people type. That can
/// need more bytes, and is then too long for a real file. Such a name stays as it is.
fn name_inside(name: &str) -> String {
    let usual = ComposingNormalizerBorrowed::new_nfc().normalize(name);
    match usual.len() {
        ..=MAX_NAME_BYTES => usual.into_owned(),
        _ => name.to_owned(),
    }
}

fn folder_of(section: &Section) -> &'static str {
    match section {
        Section::Agent(_) => OWN,
        Section::General => GENERAL,
    }
}

/// Where a command finds the file with this name, unless it is secret or missing.
pub(crate) fn path_inside(section: &Section, name: &str) -> PathBuf {
    [INSIDE, folder_of(section), &name_inside(name)]
        .iter()
        .collect()
}

/// Takes a file out of the views, in every version that is there, because no agent may read
/// it from now on. A command that runs does not find it any more, unless it has opened it
/// already.
pub(super) fn forget(contents: &Contents, section: &Section, name: &str) -> io::Result<()> {
    let views = match fs::read_dir(contents.folder().join(VIEWS)) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        views => views?,
    };
    // Those of General are in every view.
    let begin = section.agent_id().map(|id| format!("{id}-"));
    let begin = begin.unwrap_or_default();
    let key = name_key(name);
    let is_it = |name: &OsStr| name.to_str().is_some_and(|name| name_key(name) == key);
    for view in views {
        let view = view?;
        if !view.file_name().as_bytes().starts_with(begin.as_bytes()) {
            continue;
        }
        // The command may end at any moment, and its view goes with it.
        let entries = fs::read_dir(view.path().join(folder_of(section)));
        for entry in entries.into_iter().flatten().flatten() {
            if !is_it(&entry.file_name()) {
                continue;
            }
            match fs::remove_file(entry.path()) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    }
    Ok(())
}
