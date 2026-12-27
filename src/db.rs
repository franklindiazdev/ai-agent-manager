use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, ensure};
use rusqlite::backup::Progress;
use rusqlite::config::DbConfig;
use rusqlite::{Connection, Transaction, TransactionBehavior};

/// Applied in order. `PRAGMA user_version` holds how many have run.
const MIGRATIONS: &[&str] = &[
    include_str!("migrations/001.sql"),
    include_str!("migrations/002.sql"),
    include_str!("migrations/003.sql"),
    include_str!("migrations/004.sql"),
    include_str!("migrations/005.sql"),
    include_str!("migrations/006.sql"),
    include_str!("migrations/007.sql"),
];

const LATEST: i64 = MIGRATIONS.len() as i64;

/// The folder with the copies of the database, next to it.
pub const BACKUPS: &str = "backups";
const BACKUPS_KEPT: usize = 7;
/// A copy that is not finished. Always the same name, so that the next one
/// replaces what an interrupted one left.
const PARTIAL_BACKUP: &str = "manager.partial";

#[derive(Clone)]
pub struct Db {
    connection: Arc<Mutex<Connection>>,
}

impl Db {
    /// Opens the database, creating it if needed, and runs pending migrations. One
    /// that has data is copied before. One that a newer version has changed is
    /// refused as it is.
    pub fn open(path: &Path) -> anyhow::Result<Db> {
        let mut connection = connect(path)?;
        check_version(&connection, path)?;
        connection.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        // What is deleted is overwritten, and not only no longer used.
        connection.pragma_update_and_check(None, "secure_delete", "ON", |_| Ok(()))?;
        migrate(&mut connection, path)?;
        Ok(Db {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    /// Whether `open` would change a database that is there for this version. An
    /// older version that is using it at that moment cannot go on with it.
    pub fn needs_change(path: &Path) -> anyhow::Result<bool> {
        if !path.try_exists()? {
            return Ok(false);
        }
        Ok(check_version(&connect(path)?, path)? < LATEST)
    }

    /// Runs `f` with the connection on a blocking thread.
    pub async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> anyhow::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let connection = Arc::clone(&self.connection);
        tokio::task::spawn_blocking(move || {
            // A panic in an earlier call rolled back its transaction on unwind,
            // so the connection is still usable.
            let mut connection = connection.lock().unwrap_or_else(PoisonError::into_inner);
            f(&mut connection)
        })
        .await?
    }

    /// Writes `dir/manager-YYYY-MM-DD.db` (UTC) unless today's copy exists, and
    /// deletes all but the seven newest copies.
    pub async fn daily_backup(&self, dir: &Path) -> anyhow::Result<()> {
        let dir = dir.to_owned();
        self.call(move |c| {
            let today: String = c.query_row("SELECT date('now')", [], |r| r.get(0))?;
            let name = format!("manager-{today}.db");
            if !dir.join(&name).exists() {
                back_up(c, &dir, &name)?;
            }
            remove_old_backups(&dir)
        })
        .await
    }
}

fn connect(path: &Path) -> anyhow::Result<Connection> {
    Connection::open(path).with_context(|| format!("cannot open the database {}", path.display()))
}

/// For after a deletion: empties the file with the newest changes, which still has
/// what was there before. If that is not possible now, `what` is deleted all the
/// same, and the log says so.
pub(crate) fn empty_wal(connection: &Connection, what: &str) {
    if let Err(error) = checkpoint(connection) {
        eprintln!("cannot empty manager.db-wal after deleting {what}: {error}");
    }
}

fn checkpoint(connection: &Connection) -> anyhow::Result<()> {
    // For SQLite it is no error if somebody else is in the way. It only says so.
    let busy: bool =
        connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    ensure!(!busy, "another program is using the database");
    Ok(())
}

/// Copies the database to `dir/name`, and replaces what is there.
fn back_up(connection: &Connection, dir: &Path, name: &str) -> anyhow::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("cannot create {}", dir.display()))?;
    // Copied under another name, so that an interrupted copy is never taken for a
    // backup.
    let partial = dir.join(PARTIAL_BACKUP);
    match fs::remove_file(&partial) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    // SQLite would create the file with the umask's permissions.
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&partial)?;
    connection.backup("main", &partial, None::<fn(Progress)>)?;
    fs::rename(&partial, dir.join(name))?;
    // SQLite has done the same for the content. Without it, the name could be
    // missing after a loss of power.
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn remove_old_backups(dir: &Path) -> anyhow::Result<()> {
    let mut backups: Vec<PathBuf> = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<_, _>>()?;
    backups.retain(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_backup)
    });
    // The dates in the names sort from oldest to newest.
    backups.sort();
    for old in backups.iter().rev().skip(BACKUPS_KEPT) {
        fs::remove_file(old).with_context(|| format!("cannot delete {}", old.display()))?;
    }
    Ok(())
}

/// Whether the name is exactly `manager-YYYY-MM-DD.db`. Everything else in the
/// folder belongs to the operator.
fn is_backup(name: &str) -> bool {
    let date = name
        .strip_prefix("manager-")
        .and_then(|name| name.strip_suffix(".db"));
    date.is_some_and(|date| {
        date.len() == "YYYY-MM-DD".len()
            && date.bytes().enumerate().all(|(at, byte)| match at {
                4 | 7 => byte == b'-',
                _ => byte.is_ascii_digit(),
            })
    })
}

/// Before anything is written, because this program does not know what a newer
/// one keeps in the database. Returns how many migrations have run.
fn check_version(connection: &Connection, path: &Path) -> anyhow::Result<i64> {
    // Otherwise closing it would move the newest changes to the main file.
    let leave_as_it_is = DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
    connection.set_db_config(leave_as_it_is, true)?;
    let applied: i64 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
    ensure!(
        applied <= LATEST,
        "the data folder {} belongs to a newer version of AI Agent Manager: use that version, or \
         another data folder",
        path.parent().unwrap_or(path).display()
    );
    connection.set_db_config(leave_as_it_is, false)?;
    Ok(applied)
}

fn migrate(connection: &mut Connection, path: &Path) -> anyhow::Result<()> {
    // Immediate, so that two processes starting together do not both migrate.
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let applied: i64 = transaction.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if (1..LATEST).contains(&applied) {
        // With a connection of its own, because one that is about to write cannot
        // be copied. Until this one has finished, nobody else can write.
        let reader = Connection::open(path)?;
        let name = format!("before-{:03}.db", applied + 1);
        back_up(&reader, &path.with_file_name(BACKUPS), &name)
            .context("cannot copy the database before changing it, so it was not changed")?;
    }
    apply(transaction, applied)
        .context("cannot change the database for this version, so it is as before")
}

/// Runs the migrations after the first `applied` ones. If one fails, none has run.
fn apply(transaction: Transaction, applied: i64) -> anyhow::Result<()> {
    for migration in MIGRATIONS.iter().skip(applied as usize) {
        transaction.execute_batch(migration)?;
    }
    if applied < LATEST {
        transaction.pragma_update(None, "user_version", LATEST)?;
    }
    transaction.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn a_checkpoint_that_could_not_finish_is_an_error() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("manager.db");
        let db = Db::open(&path).unwrap();
        let connection = db.connection.lock().unwrap();
        // Otherwise it waits for some seconds.
        connection.busy_timeout(std::time::Duration::ZERO).unwrap();
        let wal = || fs::metadata(path.with_extension("db-wal")).unwrap().len();
        // Somebody reads what was there before the change.
        let reader = Connection::open(&path).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let count = "SELECT count(*) FROM settings";
        let read = |c: &Connection| c.query_row(count, [], |row| row.get::<_, i64>(0));
        assert_eq!(read(&reader).unwrap(), 0);
        connection
            .execute("INSERT INTO settings VALUES ('key', 'value')", [])
            .unwrap();

        let error = checkpoint(&connection).unwrap_err();

        assert_eq!(error.to_string(), "another program is using the database");
        assert!(wal() > 0);
        reader.execute_batch("COMMIT").unwrap();
        checkpoint(&connection).unwrap();
        assert_eq!(wal(), 0);
    }
}
