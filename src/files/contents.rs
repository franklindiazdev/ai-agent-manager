//! The folder `files/`: the content of each file, under an id that the app makes. Next to
//! it can be the text that it was converted to.

use std::collections::HashMap;
use std::fs::{self, DirBuilder, DirEntry, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::Context;
use rusqlite::Connection;
use uuid::Uuid;

use crate::config::Config;

/// The end of the name while no file has the content yet.
const PART: &str = "part";
/// The end of the name of the converted text.
const TEXT: &str = "txt";

#[derive(Clone)]
pub(super) struct Contents(PathBuf);

impl Contents {
    pub(super) fn of(config: &Config) -> Contents {
        Contents(config.data_dir.join("files"))
    }

    pub(super) fn folder(&self) -> &Path {
        &self.0
    }

    pub(super) fn path(&self, id: &str) -> PathBuf {
        self.0.join(id)
    }

    /// Where the converted text is, if there is one.
    pub(super) fn text_path(&self, id: &str) -> PathBuf {
        self.0.join(format!("{id}.{TEXT}"))
    }

    fn part_path(&self, id: &str) -> PathBuf {
        self.0.join(format!("{id}.{PART}"))
    }

    /// Nothing if it is missing.
    pub(super) fn open(&self, id: &str) -> anyhow::Result<Option<File>> {
        open(&self.path(id)).context("cannot open the content of a file")
    }

    /// The same for the converted text.
    pub(super) fn open_text(&self, id: &str) -> anyhow::Result<Option<File>> {
        open(&self.text_path(id)).context("cannot open the text of a document")
    }

    /// Writes a new content, which is on the disk when this returns.
    pub(super) fn write(&self, content: &[u8]) -> anyhow::Result<Part> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.0)
            .with_context(|| format!("cannot create {}", self.0.display()))?;
        let id = Uuid::new_v4().simple().to_string();
        let path = self.part_path(&id);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| format!("cannot create {}", path.display()))?;
        // From here on it goes again if something fails.
        let part = Part {
            contents: self.clone(),
            id,
            stays: false,
        };
        let written = file.write_all(content).and_then(|()| file.sync_all());
        written
            .and_then(|()| self.sync())
            .with_context(|| format!("cannot write {}", path.display()))?;
        Ok(part)
    }

    /// So that new and removed names are still so after a loss of power.
    fn sync(&self) -> io::Result<()> {
        File::open(&self.0)?.sync_all()
    }

    pub(super) fn remove_text(&self, id: &str) -> io::Result<()> {
        remove(&self.text_path(id))
    }

    /// Removes what is noted in `removed_contents`, and then the notes. What cannot be
    /// removed goes to the log and keeps its note, and the others go all the same.
    pub(super) fn remove_noted(&self, c: &Connection) -> anyhow::Result<()> {
        let noted = "SELECT content_id FROM removed_contents";
        let mut noted: Vec<String> = c
            .prepare_cached(noted)?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        noted.retain(|id| {
            let mut all_gone = true;
            for path in [self.path(id), self.text_path(id), self.part_path(id)] {
                if let Err(error) = remove(&path) {
                    eprintln!("cannot remove {}: {error}", path.display());
                    all_gone = false;
                }
            }
            all_gone
        });
        if noted.is_empty() {
            return Ok(());
        }
        if self.0.exists() {
            self.sync()?;
        }
        // Together, because an agent that was deleted can have had very many.
        let transaction = c.unchecked_transaction()?;
        let mut forget = c.prepare_cached("DELETE FROM removed_contents WHERE content_id = ?1")?;
        for id in &noted {
            forget.execute([id])?;
        }
        Ok(transaction.commit()?)
    }

    /// Finishes what an earlier run of the app has begun. Leaves folders alone. What does
    /// not work goes to the log, and does not keep the rest.
    pub(super) fn clean_up(&self, c: &Connection) -> anyhow::Result<()> {
        // Whether there should be a converted text. What is noted goes after this.
        let mut known: HashMap<String, bool> = HashMap::new();
        let mut rows = c.prepare(
            "SELECT content_id, ifnull(converted IN ('text', 'cut'), 0) FROM files
             UNION ALL SELECT content_id, 0 FROM removed_contents",
        )?;
        for row in rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))? {
            let (id, has_text) = row?;
            known.insert(id, has_text);
        }
        let entries: Vec<io::Result<DirEntry>> = match fs::read_dir(&self.0) {
            Ok(entries) => entries.collect(),
            Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
            Err(error) => vec![Err(error)],
        };
        let mut unknown = 0;
        for entry in entries {
            let entry = entry.map_err(anyhow::Error::from);
            match entry.and_then(|entry| self.settle(&entry, &known)) {
                Ok(true) => {}
                Ok(false) => unknown += 1,
                Err(error) => eprintln!("cannot clean up {}: {error:#}", self.0.display()),
            }
        }
        if unknown > 0 {
            eprintln!(
                "{} has {unknown} files that the database does not know. They stay, because \
                 it may be an older copy.",
                self.0.display()
            );
        }
        self.remove_noted(c)
    }

    /// Finishes one entry of the folder. Returns whether it belongs there.
    fn settle(&self, entry: &DirEntry, known: &HashMap<String, bool>) -> anyhow::Result<bool> {
        if entry.file_type()?.is_dir() {
            return Ok(true);
        }
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy();
        let (id, end) = name.split_once('.').unwrap_or((&name, ""));
        let settled = match (end, known.get(id)) {
            (PART, Some(_)) => fs::rename(&path, self.path(id)),
            (PART, None) | (TEXT, Some(false)) => remove(&path),
            (_, known) => return Ok(known.is_some()),
        };
        settled.with_context(|| path.display().to_string())?;
        Ok(true)
    }
}

/// A content that no file has yet. It goes when this is dropped before `keep`.
pub(super) struct Part {
    contents: Contents,
    pub(super) id: String,
    stays: bool,
}

impl Part {
    /// Gives it its name. The database says already that a file has it. So it also stays if
    /// this fails, and gets its name at the next start.
    pub(super) fn keep(mut self) -> io::Result<()> {
        self.stays = true;
        let part = self.contents.part_path(&self.id);
        fs::rename(part, self.contents.path(&self.id))
    }

    /// Makes it the text of the document with this content, in the place of an older one.
    /// It goes if that fails.
    pub(super) fn keep_as_text_of(mut self, id: &str) -> io::Result<()> {
        let part = self.contents.part_path(&self.id);
        fs::rename(part, self.contents.text_path(id))?;
        self.stays = true;
        Ok(())
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if !self.stays {
            // What stays behind goes at the next start.
            let _ = remove(&self.contents.part_path(&self.id));
        }
    }
}

/// Nothing if it is not there. An error if another program has a lease on it, because it
/// could make the app wait for a long time.
fn open(path: &Path) -> io::Result<Option<File>> {
    let mut options = OpenOptions::new();
    match options.read(true).custom_flags(libc::O_NONBLOCK).open(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        file => file.map(Some),
    }
}

/// Removes a file, if it is there.
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use super::*;

    /// As long as another program has a lease on it, it is there, but cannot be opened at
    /// once.
    #[test]
    fn opening_a_content_never_waits() {
        let tmp = tempfile::tempdir().unwrap();
        let contents = Contents(tmp.path().to_owned());
        assert!(contents.open("a").unwrap().is_none());
        fs::write(contents.path("a"), "content").unwrap();
        let holder = File::open(contents.path("a")).unwrap();
        // SAFETY: takes no pointers. The signal says that somebody wants the file, and would
        // end this program.
        let held = unsafe {
            libc::signal(libc::SIGIO, libc::SIG_IGN);
            libc::fcntl(holder.as_raw_fd(), libc::F_SETLEASE, libc::F_WRLCK)
        };
        assert_eq!(held, 0, "{}", io::Error::last_os_error());

        let error = contents.open("a").unwrap_err();

        let error = error.downcast_ref::<io::Error>().unwrap();
        assert_eq!(error.kind(), ErrorKind::WouldBlock);
        drop(holder);
        assert!(contents.open("a").unwrap().is_some());
    }
    /// Nobody else can use the database meanwhile, and each change of its own takes a while.
    #[test]
    fn many_contents_are_forgotten_in_one_change() {
        let tmp = tempfile::tempdir().unwrap();
        let c = Connection::open(tmp.path().join("a.db")).unwrap();
        c.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE removed_contents (content_id TEXT PRIMARY KEY) STRICT;
             WITH RECURSIVE ids (id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM ids LIMIT 200)
             INSERT INTO removed_contents SELECT id FROM ids;
             PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();

        Contents(tmp.path().join("files")).remove_noted(&c).unwrap();

        let left = "SELECT count(*) FROM removed_contents";
        assert_eq!(c.query_row(left, [], |row| row.get(0)), Ok(0));
        // Every change writes at least one page of 4096 bytes there.
        let written = fs::metadata(tmp.path().join("a.db-wal")).unwrap().len();
        assert!(written < 50 * 4096, "{written}");
    }
}
