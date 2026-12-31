//! The database of installs and notes.

use std::collections::BTreeSet;
use std::fs::{DirBuilder, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::types::{Assign, FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, ToSql, Transaction, TransactionBehavior};

use crate::error::{Cause, Error};

/// The version of the tables below, kept in `PRAGMA user_version`.
const VERSION: i64 = 2;

/// Kept in `PRAGMA application_id`, so that another program's database is not
/// taken for one of ours. It spells `why1`.
const APPLICATION_ID: i64 = 0x7768_7931;

/// The tables. In a unique index SQLite treats every `NULL` as different, so
/// `installs_logged` compares whether a value is known and then the value.
const SCHEMA: &str = "
    CREATE TABLE installs (
        id INTEGER PRIMARY KEY,
        package TEXT NOT NULL,
        arch TEXT,
        version TEXT,
        time INTEGER,
        local_time TEXT,
        command TEXT,
        folder TEXT,
        uid INTEGER,
        automatic INTEGER CHECK (automatic IN (0, 1)),
        source TEXT NOT NULL CHECK (source IN ('apt_log', 'shell_history')),
        utc_offset INTEGER CHECK (utc_offset IS NULL OR time IS NOT NULL),
        failed INTEGER CHECK (failed IN (0, 1))
    ) STRICT;
    CREATE UNIQUE INDEX installs_logged ON installs (
        source,
        package,
        arch IS NULL, ifnull(arch, ''),
        local_time IS NULL, ifnull(local_time, ''),
        command IS NULL, ifnull(command, '')
    ) WHERE source = 'apt_log';
    CREATE UNIQUE INDEX installs_typed ON installs (package)
        WHERE source = 'shell_history';
    CREATE TABLE notes (
        package TEXT NOT NULL PRIMARY KEY,
        text TEXT NOT NULL,
        written INTEGER NOT NULL
    ) STRICT;
    PRAGMA application_id = 2003335473;
    PRAGMA user_version = 2;
";

/// Makes version 1, which did not keep whether apt logged an error, into the
/// tables above. Its rows get `NULL` there.
const UPGRADE: &str = "
    ALTER TABLE installs ADD COLUMN failed INTEGER CHECK (failed IN (0, 1));
    PRAGMA user_version = 2;
";

/// Saves an install from apt's log. One that is already there has its unknown
/// facts filled in, and its known ones are left alone. The one exception is a
/// time without an offset, which was assumed: one with an offset replaces it,
/// and the offset comes with it. In `SET`, a bare column is the old value.
const SAVE_LOGGED: &str = "
    INSERT INTO installs
        (package, arch, version, time, command, folder, uid, automatic, source, local_time,
         utc_offset, failed)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
    ON CONFLICT (
        source,
        package,
        arch IS NULL, ifnull(arch, ''),
        local_time IS NULL, ifnull(local_time, ''),
        command IS NULL, ifnull(command, '')
    ) WHERE source = 'apt_log'
    DO UPDATE SET
        version = coalesce(version, excluded.version),
        time = iif(
            utc_offset IS NULL AND excluded.utc_offset IS NOT NULL,
            excluded.time,
            coalesce(time, excluded.time)
        ),
        utc_offset = coalesce(utc_offset, excluded.utc_offset),
        folder = coalesce(folder, excluded.folder),
        uid = coalesce(uid, excluded.uid),
        automatic = coalesce(automatic, excluded.automatic),
        failed = coalesce(failed, excluded.failed)
";

/// Finds the row of an install from apt's log that [`SAVE_LOGGED`] would leave
/// as it is: one with the same key that would gain no fact. It takes the same
/// values, and only reads.
const SAVED_ALREADY: &str = "
    SELECT 1 FROM installs
    WHERE source = 'apt_log'
        AND package = ?1
        AND (arch IS NULL) = (?2 IS NULL) AND ifnull(arch, '') = ifnull(?2, '')
        AND (local_time IS NULL) = (?10 IS NULL)
        AND ifnull(local_time, '') = ifnull(?10, '')
        AND (command IS NULL) = (?5 IS NULL) AND ifnull(command, '') = ifnull(?5, '')
        AND NOT (
            version IS NULL AND ?3 IS NOT NULL
            OR time IS NULL AND ?4 IS NOT NULL
            OR utc_offset IS NULL AND ?11 IS NOT NULL
            OR folder IS NULL AND ?6 IS NOT NULL
            OR uid IS NULL AND ?7 IS NOT NULL
            OR automatic IS NULL AND ?8 IS NOT NULL
            OR failed IS NULL AND ?12 IS NOT NULL
        )
";

/// How long to wait for another copy that is writing.
const WAIT: Duration = Duration::from_secs(15);

/// Saves an install from shell history, of which there is one per package: the
/// latest. The saved row changes only if its time is unknown, or the new one is
/// the same or later. So an earlier or undated command leaves a dated row whole,
/// and of two undated ones the last saved is kept. The same command and time
/// fill in unknown facts. Any other replaces every fact, so that those of two
/// commands never mix. In `SET` and `WHERE`, a bare column is the old value.
const SAVE_TYPED: &str = "
    INSERT INTO installs
        (package, arch, version, time, command, folder, uid, automatic, source, local_time,
         utc_offset, failed)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
    ON CONFLICT (package) WHERE source = 'shell_history'
    DO UPDATE SET (arch, version, time, command, folder, uid, automatic) = (
        SELECT
            iif(same, coalesce(arch, excluded.arch), excluded.arch),
            iif(same, coalesce(version, excluded.version), excluded.version),
            excluded.time,
            excluded.command,
            iif(same, coalesce(folder, excluded.folder), excluded.folder),
            iif(same, coalesce(uid, excluded.uid), excluded.uid),
            iif(same, coalesce(automatic, excluded.automatic), excluded.automatic)
        FROM (SELECT command IS excluded.command AND time IS excluded.time AS same)
    )
    WHERE time IS NULL OR excluded.time >= time
";

/// Where an install was learned from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Source {
    AptLog,
    ShellHistory,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Source::AptLog => "apt_log",
            Source::ShellHistory => "shell_history",
        }
    }
}

impl ToSql for Source {
    fn to_sql(&self, assign: Assign) -> rusqlite::Result<()> {
        self.name().to_sql(assign)
    }
}

impl FromSql for Source {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let name = value.as_str()?;
        [Source::AptLog, Source::ShellHistory]
            .into_iter()
            .find(|source| source.name() == name)
            .ok_or(FromSqlError::InvalidType)
    }
}

/// One time a package was installed. `None` is a fact nobody recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct Install {
    pub package: String,
    pub arch: Option<String>,
    pub version: Option<String>,
    /// Seconds since 1970.
    pub time: Option<i64>,
    /// Local time as apt wrote it. It tells apt's entries apart, since `time`
    /// depends on the time zone of the import. `None` for shell history.
    pub local_time: Option<String>,
    /// Seconds ahead of UTC that `time` was worked out with, if that is known.
    /// Without it, `time` assumes the zone of the import.
    pub utc_offset: Option<i32>,
    pub command: Option<String>,
    pub folder: Option<String>,
    pub uid: Option<u32>,
    /// Installed because another package needed it.
    pub automatic: Option<bool>,
    /// Apt logged an error for the run, so the package may not have been fully
    /// installed. `None` for shell history.
    pub failed: Option<bool>,
    pub source: Source,
}

/// The open database.
pub struct Store {
    connection: Connection,
    path: PathBuf,
    /// Why the database is still of version 1. It can be read, but no installs
    /// can be saved in it.
    not_upgraded: Option<String>,
}

impl Store {
    /// Opens the database, creating it and its folder if need be. What is
    /// created here is for this user alone. One of version 1 is upgraded, or if
    /// that fails, opened as it is, to be read.
    ///
    /// # Errors
    ///
    /// If the folder or database cannot be used, a newer version wrote it, it
    /// is another program's, or the path is a link to nothing.
    pub fn open(path: &Path) -> Result<Store, Error> {
        Store::open_waiting(path, WAIT)
    }

    /// As [`Store::open`], waiting `wait` for another copy that is writing.
    fn open_waiting(path: &Path, wait: Duration) -> Result<Store, Error> {
        if let Some(folder) = path.parent() {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(folder)
                .map_err(|cause| Error::File {
                    path: folder.to_path_buf(),
                    cause: cause.into(),
                })?;
        }
        // SQLite would create the file the link points at, for others to read.
        if path.is_symlink() && matches!(path.try_exists(), Ok(false)) {
            return Err(Error::File {
                path: path.to_path_buf(),
                cause: "it is a symbolic link to a file that does not exist".into(),
            });
        }
        create_private(path).map_err(|cause| Error::File {
            path: path.to_path_buf(),
            cause: cause.into(),
        })?;
        let (connection, not_upgraded) = connect(path, wait).map_err(|cause| Error::Database {
            path: path.to_path_buf(),
            cause,
        })?;
        Ok(Store {
            connection,
            path: path.to_path_buf(),
            not_upgraded,
        })
    }

    fn failed(&self, cause: impl Into<Cause>) -> Error {
        Error::Database {
            path: self.path.clone(),
            cause: cause.into(),
        }
    }

    /// Turns local time, as `2026-03-14 10:20:30`, into seconds since 1970.
    /// `None` if it is not a time of that shape, or the clocks skipped it. When
    /// the clocks go back and an hour happens twice, a time in it gives one of
    /// the two, depending on the time zone, and cannot tell which was meant.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn to_epoch(&self, local: &str) -> Result<Option<i64>, Error> {
        // SQLite reads far more than this shape: `now`, a bare number, and
        // 30 February. None of those come back as they went in. A signed year
        // does, but is longer than the shape.
        self.connection
            .query_row(
                "SELECT iif(
                     length(?1) = 19 AND
                     datetime(unixepoch(?1, 'utc'), 'unixepoch', 'localtime') = ?1,
                     unixepoch(?1, 'utc'),
                     NULL
                 )",
                [local],
                |row| row.get(0),
            )
            .map_err(|cause| self.failed(cause))
    }

    /// Reads local time, of the same shape as for [`Store::to_epoch`], as if it
    /// were UTC, so that clock readings can be compared and offsets taken off.
    /// `None` if it is not a time of that shape.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn read_as_utc(&self, local: &str) -> Result<Option<i64>, Error> {
        self.connection
            .query_row(
                "SELECT iif(
                     length(?1) = 19 AND datetime(unixepoch(?1), 'unixepoch') = ?1,
                     unixepoch(?1),
                     NULL
                 )",
                [local],
                |row| row.get(0),
            )
            .map_err(|cause| self.failed(cause))
    }

    /// Turns seconds since 1970 into local time, as `2026-03-14 10:20`. `None`
    /// if that is not a date that can be written so.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn to_local(&self, epoch: i64) -> Result<Option<String>, Error> {
        self.connection
            .query_row(
                "SELECT strftime('%Y-%m-%d %H:%M', ?1, 'unixepoch', 'localtime')",
                [epoch],
                |row| row.get(0),
            )
            .map_err(|cause| self.failed(cause))
    }

    /// Saves installs, all or none of them, and returns how many are new. With
    /// nothing to add to apt's rows, it only reads.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn save(&mut self, installs: &[Install]) -> Result<usize, Error> {
        if let Some(why) = &self.not_upgraded {
            return Err(self.failed(why.clone()));
        }
        save(&mut self.connection, installs).map_err(|cause| self.failed(cause))
    }

    /// The packages that have a row from apt's logs.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn logged_packages(&self) -> Result<BTreeSet<String>, Error> {
        self.connection
            .prepare("SELECT package FROM installs WHERE source = ?1")
            .and_then(|mut statement| {
                statement
                    .query_map([Source::AptLog.name()], |row| row.get(0))?
                    .collect()
            })
            .map_err(|cause| self.failed(cause))
    }

    /// Every install of one package: the latest first and undated ones last. Of
    /// those with the same time, the one saved last comes first. A row without
    /// a time goes by what apt wrote, read as UTC, which only serves to order.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn history(&self, package: &str) -> Result<Vec<Install>, Error> {
        self.installs(
            "SELECT * FROM installs WHERE package = ?1
             ORDER BY coalesce(time, unixepoch(local_time)) IS NULL,
                      coalesce(time, unixepoch(local_time)) DESC, id DESC",
            [package],
        )
    }

    /// Every install: the oldest first and undated ones last. Of those with the
    /// same time, the one saved first comes first. A row without a time goes by
    /// what apt wrote, as in [`Store::history`].
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn diary(&self) -> Result<Vec<Install>, Error> {
        self.installs(
            "SELECT * FROM installs
             ORDER BY coalesce(time, unixepoch(local_time)) IS NULL,
                      coalesce(time, unixepoch(local_time)), id",
            [],
        )
    }

    fn installs(&self, sql: &str, values: impl rusqlite::Params) -> Result<Vec<Install>, Error> {
        self.connection
            .prepare(sql)
            .and_then(|mut statement| statement.query_map(values, install)?.collect())
            .map_err(|cause| self.failed(cause))
    }

    /// The note on a package, if one was written.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn note(&self, package: &str) -> Result<Option<String>, Error> {
        self.connection
            .query_row(
                "SELECT text FROM notes WHERE package = ?1",
                [package],
                |row| row.get(0),
            )
            .optional()
            .map_err(|cause| self.failed(cause))
    }

    /// Writes the note on a package that has none. Says whether it did.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn add_note(&mut self, package: &str, text: &str) -> Result<bool, Error> {
        // One statement, so no other note can come between a look and a write.
        self.connection
            .execute(
                "INSERT INTO notes (package, text, written) VALUES (?1, ?2, unixepoch())
                 ON CONFLICT (package) DO NOTHING",
                [package, text],
            )
            .map(|added| added > 0)
            .map_err(|cause| self.failed(cause))
    }

    /// Writes the note on a package, replacing any other.
    ///
    /// # Errors
    ///
    /// If the database fails.
    pub fn set_note(&mut self, package: &str, text: &str) -> Result<(), Error> {
        // One statement is its own transaction, and takes the write lock at once.
        self.connection
            .execute(
                "INSERT INTO notes (package, text, written) VALUES (?1, ?2, unixepoch())
                 ON CONFLICT (package)
                 DO UPDATE SET text = excluded.text, written = excluded.written",
                [package, text],
            )
            .map(drop)
            .map_err(|cause| self.failed(cause))
    }
}

/// A transaction that takes the write lock at once, so that a second writer
/// waits for it. One that reads first and locks later fails instead.
fn write(connection: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    connection.transaction_with_behavior(TransactionBehavior::Immediate)
}

fn version(connection: &Connection) -> rusqlite::Result<i64> {
    connection.query_row("PRAGMA user_version", [], |row| row.get(0))
}

/// Which program the database belongs to, or 0 if none has said.
fn application_id(connection: &Connection) -> rusqlite::Result<i64> {
    connection.query_row("PRAGMA application_id", [], |row| row.get(0))
}

/// Creates an empty database file that only this user can read, unless there
/// is a file already. SQLite would create one that others can read, and gives
/// its journal the mode of the database.
fn create_private(path: &Path) -> std::io::Result<()> {
    let created = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path);
    match created {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(error),
        // A file that is there is not opened: closing it would drop the locks
        // that SQLite holds on it.
        Ok(_) | Err(_) => Ok(()),
    }
}

const NOT_OURS: &str = "it is not a why-installed database";

/// Makes a version 1 database one of the present version, all or nothing.
fn upgrade(connection: &mut Connection) -> rusqlite::Result<()> {
    let transaction = write(connection)?;
    // Another process may have upgraded it while this one waited.
    if version(&transaction)? == 1 {
        transaction.execute_batch(UPGRADE)?;
    }
    transaction.commit()
}

/// Opens the database and makes sure it has the tables. The second value says
/// why it could not be upgraded, if it is still of version 1.
fn connect(path: &Path, wait: Duration) -> Result<(Connection, Option<String>), Cause> {
    let mut connection = Connection::open(path)?;
    connection.busy_timeout(wait)?;
    let mut found = version(&connection)?;
    if found == 0 {
        let transaction = write(&mut connection)?;
        // Another process may have made the tables while this one waited.
        found = version(&transaction)?;
        if found == 0 {
            let objects: i64 =
                transaction
                    .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
            // Even an empty one may be marked as another program's.
            if objects != 0 || application_id(&transaction)? != 0 {
                return Err(NOT_OURS.into());
            }
            transaction.execute_batch(SCHEMA)?;
            transaction.commit()?;
            found = VERSION;
        }
    }
    if application_id(&connection)? != APPLICATION_ID {
        return Err(NOT_OURS.into());
    }
    let mut not_upgraded = None;
    if found == 1 {
        let upgraded = upgrade(&mut connection);
        found = version(&connection)?;
        if found == 1 {
            // A read-only database or a full disk still has its facts to give.
            not_upgraded = upgraded.err().map(|error| {
                format!("it could not be upgraded to database version {VERSION}: {error}")
            });
        }
    }
    if found != VERSION && not_upgraded.is_none() {
        return Err(format!(
            "it was written by a newer why-installed (database version {found}, \
             this one knows {VERSION}); update why-installed"
        )
        .into());
    }
    Ok((connection, not_upgraded))
}

fn save(connection: &mut Connection, installs: &[Install]) -> rusqlite::Result<usize> {
    const COUNT: &str = "SELECT count(*) FROM installs";
    // With nothing to write, many copies do not queue for the lock, and a
    // database that cannot be written is no trouble.
    if adds_nothing(connection, installs)? {
        return Ok(0);
    }
    let transaction = write(connection)?;
    let before: i64 = transaction.query_row(COUNT, [], |row| row.get(0))?;
    // Preparing once, not for every row, keeps the write lock short. The
    // statements borrow the transaction, so they end before the commit.
    {
        let mut logged = transaction.prepare(SAVE_LOGGED)?;
        let mut typed = transaction.prepare(SAVE_TYPED)?;
        for install in installs {
            let statement = match install.source {
                Source::AptLog => &mut logged,
                Source::ShellHistory => &mut typed,
            };
            statement.execute(values(install))?;
        }
    }
    let after: i64 = transaction.query_row(COUNT, [], |row| row.get(0))?;
    transaction.commit()?;
    // Rows are only ever added here, so this cannot go below zero.
    usize::try_from(after.saturating_sub(before))
        .map_err(|cause| rusqlite::Error::ToSqlConversionFailure(cause.into()))
}

/// The values of an install, in the order that the statements number them.
fn values(install: &Install) -> [&dyn ToSql; 12] {
    [
        &install.package,
        &install.arch,
        &install.version,
        &install.time,
        &install.command,
        &install.folder,
        &install.uid,
        &install.automatic,
        &install.source,
        &install.local_time,
        &install.utc_offset,
        &install.failed,
    ]
}

/// Whether saving the installs would change no row. Only apt's rows can be told
/// so: one from shell history is always written. A row of apt's only ever gains
/// facts, so what adds nothing now still adds nothing later, and no write lock
/// is needed to keep it so.
fn adds_nothing(connection: &mut Connection, installs: &[Install]) -> rusqlite::Result<bool> {
    // One transaction, so that the lock for reading is taken only once. It
    // ends here, without ever asking for more.
    let transaction = connection.transaction()?;
    let mut saved = transaction.prepare(SAVED_ALREADY)?;
    for install in installs {
        if install.source != Source::AptLog || !saved.exists(values(install))? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn install(row: &Row<'_>) -> rusqlite::Result<Install> {
    Ok(Install {
        package: row.get("package")?,
        arch: row.get("arch")?,
        version: row.get("version")?,
        time: row.get("time")?,
        local_time: row.get("local_time")?,
        utc_offset: row.get("utc_offset")?,
        command: row.get("command")?,
        folder: row.get("folder")?,
        uid: row.get("uid")?,
        automatic: row.get("automatic")?,
        // A database that could not be upgraded has no such column.
        failed: match row.as_ref().column_index("failed") {
            Ok(column) => row.get(column)?,
            Err(_) => None,
        },
        source: row.get("source")?,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Barrier, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    use rusqlite::Connection;

    use super::{Install, Source, Store};

    /// A folder of its own for one test, removed afterwards.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Scratch {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "why-installed-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Scratch(path)
        }

        fn database(&self) -> PathBuf {
            self.0.join("data/why.db")
        }

        fn store(&self) -> Store {
            Store::open(&self.database()).unwrap()
        }

        /// A second connection that goes around [`Store`].
        fn direct(&self) -> Connection {
            Connection::open(self.database()).unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    /// An install of which only the package and source are known.
    fn bare(package: &str, source: Source) -> Install {
        Install {
            package: package.to_string(),
            arch: None,
            version: None,
            time: None,
            local_time: None,
            utc_offset: None,
            command: None,
            folder: None,
            uid: None,
            automatic: None,
            failed: None,
            source,
        }
    }

    fn logged() -> Install {
        Install {
            arch: Some("amd64".to_string()),
            version: Some("1.0-1".to_string()),
            time: Some(1_000),
            local_time: Some("1970-01-01 00:16:40".to_string()),
            command: Some("apt install ripgrep".to_string()),
            ..bare("ripgrep", Source::AptLog)
        }
    }

    fn typed(command: &str, time: i64) -> Install {
        Install {
            command: Some(command.to_string()),
            time: Some(time),
            ..bare("ripgrep", Source::ShellHistory)
        }
    }

    /// The facts that are not part of what makes an install the same one.
    fn with_details(install: Install, folder: &str, uid: u32, automatic: bool) -> Install {
        Install {
            version: Some(format!("version of {folder}")),
            folder: Some(folder.to_string()),
            uid: Some(uid),
            automatic: Some(automatic),
            ..install
        }
    }

    #[test]
    fn saving_twice_adds_nothing() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        let installs = [logged(), bare("jq", Source::AptLog)];
        assert_eq!(store.save(&installs).unwrap(), 2);
        assert_eq!(store.save(&installs).unwrap(), 0);
        assert_eq!(store.diary().unwrap(), installs);
    }

    #[test]
    fn fills_in_a_folder_later() {
        for install in [logged(), typed("apt install ripgrep", 1_000)] {
            let scratch = Scratch::new();
            let mut store = scratch.store();
            let unfilled = Install {
                version: None,
                ..install
            };
            let filled = with_details(unfilled.clone(), "/home/sam/web", 1000, false);
            let other = with_details(unfilled.clone(), "/tmp", 0, true);

            assert_eq!(store.save(std::slice::from_ref(&unfilled)).unwrap(), 1);
            assert_eq!(store.save(std::slice::from_ref(&filled)).unwrap(), 0);
            assert_eq!(
                store.history("ripgrep").unwrap(),
                std::slice::from_ref(&filled)
            );
            // Neither an unknown fact nor a different one changes a known one.
            assert_eq!(store.save(&[unfilled, other]).unwrap(), 0);
            assert_eq!(store.history("ripgrep").unwrap(), [filled]);
        }
    }

    /// Another time zone turns apt's text into another number.
    #[test]
    fn the_same_local_time_is_the_same_install() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        assert_eq!(store.save(&[logged()]).unwrap(), 1);
        for time in [Some(4_600), None] {
            let elsewhere = Install { time, ..logged() };
            assert_eq!(store.save(&[elsewhere]).unwrap(), 0, "{time:?}");
        }
        assert_eq!(store.history("ripgrep").unwrap(), [logged()]);
    }

    #[test]
    fn fills_in_an_unknown_time() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        let untimed = Install {
            time: None,
            ..logged()
        };
        assert_eq!(store.save(&[untimed]).unwrap(), 1);
        assert_eq!(store.save(&[logged()]).unwrap(), 0);
        assert_eq!(store.history("ripgrep").unwrap(), [logged()]);
    }

    /// `logged`, with a time that is known to be right.
    fn exact(time: i64, offset: i32) -> Install {
        Install {
            time: Some(time),
            utc_offset: Some(offset),
            ..logged()
        }
    }

    #[test]
    fn an_exact_time_replaces_an_assumed_one() {
        let untimed = Install {
            time: None,
            ..logged()
        };
        for first in [logged(), untimed] {
            let scratch = Scratch::new();
            let mut store = scratch.store();
            assert_eq!(store.save(std::slice::from_ref(&first)).unwrap(), 1);
            assert_eq!(store.save(&[exact(4_600, -3_600)]).unwrap(), 0);
            assert_eq!(
                store.history("ripgrep").unwrap(),
                [exact(4_600, -3_600)],
                "{first:?}"
            );
        }
    }

    #[test]
    fn keeps_an_exact_time() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        assert_eq!(store.save(&[exact(4_600, -3_600)]).unwrap(), 1);
        let assumed = Install {
            time: Some(9_000),
            ..logged()
        };
        let untimed = Install {
            time: None,
            ..logged()
        };
        assert_eq!(
            store
                .save(&[assumed, untimed, exact(8_200, -7_200)])
                .unwrap(),
            0
        );
        assert_eq!(store.history("ripgrep").unwrap(), [exact(4_600, -3_600)]);
    }

    /// An offset of 0 is as good as any other.
    #[test]
    fn an_offset_of_zero_makes_a_time_exact() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        store.save(&[logged()]).unwrap();
        store.save(&[exact(1_000, 0)]).unwrap();
        store.save(&[exact(8_200, -7_200)]).unwrap();
        assert_eq!(store.history("ripgrep").unwrap(), [exact(1_000, 0)]);
    }

    #[test]
    fn refuses_an_offset_without_a_time() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        let install = Install {
            time: None,
            utc_offset: Some(0),
            ..logged()
        };
        let error = store.save(&[install]).unwrap_err().to_string();
        assert!(error.contains("CHECK"), "{error}");
    }

    #[test]
    fn lists_what_the_apt_logs_explain() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        store
            .save(&[
                logged(),
                bare("jq", Source::AptLog),
                bare("fd-find", Source::ShellHistory),
            ])
            .unwrap();
        let logged: Vec<String> = store.logged_packages().unwrap().into_iter().collect();
        assert_eq!(logged, ["jq", "ripgrep"]);
    }

    #[test]
    fn keeps_unknowns() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        for source in [Source::AptLog, Source::ShellHistory] {
            assert_eq!(store.save(&[bare("jq", source)]).unwrap(), 1);
            assert_eq!(store.save(&[bare("jq", source)]).unwrap(), 0);
        }
        assert_eq!(
            store.diary().unwrap(),
            [bare("jq", Source::AptLog), bare("jq", Source::ShellHistory)]
        );
    }

    #[test]
    fn keeps_every_fact() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        let install = Install {
            failed: Some(true),
            ..with_details(logged(), "/home/sam/web", u32::MAX, true)
        };
        store.save(std::slice::from_ref(&install)).unwrap();
        assert_eq!(store.history("ripgrep").unwrap(), [install]);
    }

    /// Turns one install into another.
    type Change = fn(&mut Install);

    #[test]
    fn a_different_install_is_another_row() {
        let changes: [(&str, Change); 9] = [
            ("package", |i| i.package = "jq".to_string()),
            ("arch", |i| i.arch = Some("i386".to_string())),
            ("unknown arch", |i| i.arch = None),
            ("empty arch", |i| i.arch = Some(String::new())),
            ("local time", |i| {
                i.local_time = Some("1970-01-01 00:33:20".to_string());
            }),
            ("unknown local time", |i| i.local_time = None),
            ("empty local time", |i| i.local_time = Some(String::new())),
            ("unknown command", |i| i.command = None),
            ("empty command", |i| i.command = Some(String::new())),
        ];
        let scratch = Scratch::new();
        let mut store = scratch.store();
        assert_eq!(store.save(&[logged()]).unwrap(), 1);
        for (name, change) in changes {
            let mut install = logged();
            change(&mut install);
            assert_eq!(store.save(&[install]).unwrap(), 1, "{name}");
        }
    }

    #[test]
    fn rejects_an_unknown_source() {
        let scratch = Scratch::new();
        scratch.store();
        let direct = scratch.direct();
        let insert = "INSERT INTO installs (package, source) VALUES ('jq', ?1)";
        direct.execute(insert, ["apt_log"]).unwrap();
        let error = direct.execute(insert, ["guess"]).unwrap_err();
        assert!(error.to_string().contains("CHECK"), "{error}");
    }

    /// Bash history has times only if the user asked for them, so an undated
    /// row is the usual kind.
    #[test]
    fn fills_in_an_undated_shell_history_row() {
        let undated = || Install {
            command: Some("apt install ripgrep".to_string()),
            ..bare("ripgrep", Source::ShellHistory)
        };
        let built_for = |arch: &str| Install {
            arch: Some(arch.to_string()),
            ..undated()
        };
        let scratch = Scratch::new();
        let mut store = scratch.store();
        assert_eq!(store.save(&[undated()]).unwrap(), 1);
        assert_eq!(store.save(&[built_for("amd64")]).unwrap(), 0);
        assert_eq!(store.history("ripgrep").unwrap(), [built_for("amd64")]);
        // Neither an unknown fact nor a different one changes a known one.
        assert_eq!(store.save(&[undated(), built_for("i386")]).unwrap(), 0);
        assert_eq!(store.history("ripgrep").unwrap(), [built_for("amd64")]);
    }

    #[test]
    fn two_saves_at_once_count_each_new_row_once() {
        let scratch = Scratch::new();
        let mut first = scratch.store();
        let mut second = scratch.store();
        // While this lock is held, both saves start and then wait.
        let other = scratch.direct();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        thread::scope(|scope| {
            let one = scope.spawn(|| first.save(&[logged(), bare("jq", Source::AptLog)]));
            let two = scope.spawn(|| second.save(&[logged(), bare("fd-find", Source::AptLog)]));
            thread::sleep(Duration::from_millis(200));
            other.execute_batch("ROLLBACK").unwrap();
            let new = one.join().unwrap().unwrap() + two.join().unwrap().unwrap();
            assert_eq!(new, 3);
        });
        assert_eq!(scratch.store().diary().unwrap().len(), 3);
    }

    #[test]
    fn a_batch_of_both_sources_is_saved_whole_or_not_at_all() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        let first = || typed("apt install ripgrep", 1_000);
        let second = || typed("apt install ripgrep jq", 2_000);
        assert_eq!(store.save(&[first(), logged(), second()]).unwrap(), 2);
        assert_eq!(store.diary().unwrap(), [logged(), second()]);
        assert_eq!(store.save(&[first(), logged(), second()]).unwrap(), 0);

        scratch
            .direct()
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON installs WHEN new.package = 'bad'
                 BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
            )
            .unwrap();
        // The rows already there are changed before the batch fails.
        let filled = with_details(logged(), "/home/sam/web", 1000, false);
        let third = typed("apt install ripgrep fd-find", 3_000);
        store
            .save(&[third, filled, bare("bad", Source::ShellHistory)])
            .unwrap_err();
        assert_eq!(store.diary().unwrap(), [logged(), second()]);
    }

    /// A shell-history row for `ripgrep` whose time bash did not save.
    fn undated(command: &str) -> Install {
        Install {
            time: None,
            ..typed(command, 0)
        }
    }

    #[test]
    fn replaces_shell_history_rows() {
        let dated = || typed("apt install ripgrep", 1_000);
        let cases = [
            ("same time", dated(), typed("apt install ripgrep jq", 1_000)),
            ("later", dated(), typed("apt install ripgrep", 2_000)),
            (
                "dated after undated",
                undated("apt install ripgrep"),
                dated(),
            ),
            (
                "undated after undated",
                undated("apt install ripgrep"),
                undated("apt install ripgrep jq"),
            ),
        ];
        for (name, first, second) in cases {
            let scratch = Scratch::new();
            let mut store = scratch.store();
            let first = with_details(first, "/tmp", 1000, false);
            assert_eq!(store.save(&[first]).unwrap(), 1);
            assert_eq!(
                store.save(std::slice::from_ref(&second)).unwrap(),
                0,
                "{name}"
            );
            // Nothing of the first command is left.
            assert_eq!(store.history("ripgrep").unwrap(), [second], "{name}");
        }
    }

    #[test]
    fn keeps_the_latest_shell_history_row() {
        let saved = || {
            with_details(
                typed("apt install ripgrep", 2_000),
                "/home/sam/web",
                1000,
                false,
            )
        };
        let cases = [
            ("earlier", typed("apt install ripgrep jq", 1_000)),
            ("same command, earlier", typed("apt install ripgrep", 1_000)),
            ("unknown time", undated("apt install ripgrep jq")),
            ("same command, unknown time", undated("apt install ripgrep")),
        ];
        for (name, second) in cases {
            let scratch = Scratch::new();
            let mut store = scratch.store();
            assert_eq!(store.save(&[saved()]).unwrap(), 1);
            let second = with_details(second, "/tmp", 0, true);
            assert_eq!(store.save(&[second]).unwrap(), 0, "{name}");
            assert_eq!(store.history("ripgrep").unwrap(), [saved()], "{name}");
        }
    }

    /// Zero is a time like any other, and unknown is not zero.
    #[test]
    fn an_unknown_time_is_not_time_zero() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        let at_zero = || typed("apt install ripgrep", 0);
        store.save(&[at_zero()]).unwrap();
        store.save(&[undated("apt install ripgrep jq")]).unwrap();
        assert_eq!(store.history("ripgrep").unwrap(), [at_zero()]);

        let scratch = Scratch::new();
        let mut store = scratch.store();
        let before_1970 = || typed("apt install ripgrep jq", -1);
        store.save(&[undated("apt install ripgrep")]).unwrap();
        store.save(&[before_1970()]).unwrap();
        assert_eq!(store.history("ripgrep").unwrap(), [before_1970()]);
    }

    #[test]
    fn keeps_the_latest_of_a_batch_in_either_order() {
        let later = || typed("apt install ripgrep", 2_000);
        let earlier = || typed("apt install ripgrep jq", 1_000);
        for batch in [[later(), earlier()], [earlier(), later()]] {
            let scratch = Scratch::new();
            let mut store = scratch.store();
            assert_eq!(store.save(&batch).unwrap(), 1);
            assert_eq!(store.history("ripgrep").unwrap(), [later()]);
            assert_eq!(store.save(&batch).unwrap(), 0);
            assert_eq!(store.history("ripgrep").unwrap(), [later()]);
        }
    }

    #[test]
    fn reinstall_keeps_the_note() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        assert_eq!(store.note("ripgrep").unwrap(), None);
        store
            .set_note("ripgrep", "for searching the web app")
            .unwrap();
        let later = || Install {
            time: Some(2_000),
            local_time: Some("1970-01-01 00:33:20".to_string()),
            ..logged()
        };
        assert_eq!(store.save(&[later()]).unwrap(), 1);
        assert_eq!(store.save(&[logged()]).unwrap(), 1);
        assert_eq!(store.history("ripgrep").unwrap(), [later(), logged()]);
        assert_eq!(
            store.note("ripgrep").unwrap().as_deref(),
            Some("for searching the web app")
        );
        assert_eq!(store.note("jq").unwrap(), None);
    }

    #[test]
    fn a_new_note_replaces_the_old_one() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        store.set_note("jq", "first").unwrap();
        store
            .set_note("jq", "it's \"quoted\"; DROP TABLE notes")
            .unwrap();
        drop(store);
        assert_eq!(
            scratch.store().note("jq").unwrap().as_deref(),
            Some("it's \"quoted\"; DROP TABLE notes")
        );
    }

    #[test]
    fn keeps_a_fixed_order() {
        let at = |command: &str, time: Option<i64>| Install {
            command: Some(command.to_string()),
            time,
            local_time: None,
            ..logged()
        };
        let scratch = Scratch::new();
        let mut store = scratch.store();
        store
            .save(&[
                at("undated 1", None),
                at("late 1", Some(2_000)),
                at("early", Some(1_000)),
                at("undated 2", None),
                at("late 2", Some(2_000)),
            ])
            .unwrap();
        let commands = |installs: Vec<Install>| -> Vec<String> {
            installs.into_iter().filter_map(|i| i.command).collect()
        };
        assert_eq!(
            commands(store.history("ripgrep").unwrap()),
            ["late 2", "late 1", "early", "undated 2", "undated 1"]
        );
        assert_eq!(
            commands(store.diary().unwrap()),
            ["early", "late 1", "late 2", "undated 1", "undated 2"]
        );
    }

    #[test]
    fn sorts_by_apt_text_when_the_time_is_unknown() {
        let at = |command: &str, time: Option<i64>, local: Option<&str>| Install {
            command: Some(command.to_string()),
            time,
            local_time: local.map(str::to_string),
            ..logged()
        };
        let scratch = Scratch::new();
        let mut store = scratch.store();
        store
            .save(&[
                at("undated", None, None),
                at("late", Some(3_000), Some("1970-01-01 00:50:00")),
                at("skipped hour", None, Some("1970-01-01 00:33:20")),
                at("early", Some(1_000), Some("1970-01-01 00:16:40")),
            ])
            .unwrap();
        let commands = |installs: Vec<Install>| -> Vec<String> {
            installs.into_iter().filter_map(|i| i.command).collect()
        };
        assert_eq!(
            commands(store.history("ripgrep").unwrap()),
            ["late", "skipped hour", "early", "undated"]
        );
        assert_eq!(
            commands(store.diary().unwrap()),
            ["early", "skipped hour", "late", "undated"]
        );
    }

    #[test]
    fn a_failed_save_leaves_nothing_behind() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        scratch
            .direct()
            .execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON installs WHEN new.package = 'bad'
                 BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
            )
            .unwrap();
        let error = store
            .save(&[logged(), bare("bad", Source::AptLog)])
            .unwrap_err();
        assert!(error.to_string().contains("refused by the test"), "{error}");
        assert!(error.to_string().contains("why.db"), "{error}");
        assert_eq!(store.diary().unwrap(), []);
    }

    #[test]
    fn second_writer_waits() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        let other = scratch.direct();
        let (locked, wait_for_lock) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(move || {
                other.execute_batch("BEGIN IMMEDIATE").unwrap();
                locked.send(()).unwrap();
                thread::sleep(Duration::from_millis(200));
                other.execute_batch("COMMIT").unwrap();
            });
            wait_for_lock.recv().unwrap();
            let start = Instant::now();
            assert_eq!(store.save(&[logged()]).unwrap(), 1);
            assert!(start.elapsed() >= Duration::from_millis(150));
        });
    }

    /// The time the tool waits for another writer.
    #[test]
    fn waits_fifteen_seconds_for_a_lock() {
        let scratch = Scratch::new();
        let waits: i64 = scratch
            .store()
            .connection
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(waits, 15_000);
    }

    #[test]
    fn saves_what_adds_nothing_without_the_write_lock() {
        let scratch = Scratch::new();
        let mut store = scratch.store();
        let known = with_details(exact(4_600, -3_600), "/home/sam/web", 1000, false);
        let unknown = bare("jq", Source::AptLog);
        store.save(&[known.clone(), unknown.clone()]).unwrap();
        let other = scratch.direct();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let start = Instant::now();
        // The same, fewer facts, and other ones, which change nothing.
        let elsewhere = with_details(exact(9_000, 0), "/tmp", 0, true);
        for install in [known, unknown, logged(), elsewhere] {
            assert_eq!(store.save(&[install]).unwrap(), 0);
        }
        assert_eq!(store.save(&[]).unwrap(), 0);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    /// Each fact alone is enough for the row to be written.
    #[test]
    fn writes_a_row_that_would_gain_any_one_fact() {
        let gains: [(&str, Change); 7] = [
            ("version", |i| i.version = Some("2.0".to_string())),
            ("time", |i| i.time = Some(1_000)),
            ("offset", |i| i.utc_offset = Some(0)),
            ("folder", |i| i.folder = Some("/home/sam/web".to_string())),
            ("uid", |i| i.uid = Some(1000)),
            ("automatic", |i| i.automatic = Some(false)),
            ("failed", |i| i.failed = Some(false)),
        ];
        for (name, gain) in gains {
            let scratch = Scratch::new();
            let mut store = scratch.store();
            let mut first = Install {
                version: None,
                time: None,
                ..logged()
            };
            // An offset comes only with a time.
            if name == "offset" {
                first.time = Some(1_000);
            }
            store.save(std::slice::from_ref(&first)).unwrap();
            let mut second = first;
            gain(&mut second);
            assert_eq!(store.save(std::slice::from_ref(&second)).unwrap(), 0);
            assert_eq!(store.history("ripgrep").unwrap(), [second], "{name}");
        }
    }

    #[test]
    fn opens_a_new_database_twice_at_once() {
        let scratch = Scratch::new();
        let path = scratch.database();
        fs::create_dir(scratch.0.join("data")).unwrap();
        // While this lock is held, both see a new database and then wait.
        let other = scratch.direct();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let ready = Barrier::new(3);
        thread::scope(|scope| {
            let open = || {
                ready.wait();
                Store::open(&path).map(drop)
            };
            let first = scope.spawn(open);
            let second = scope.spawn(open);
            ready.wait();
            thread::sleep(Duration::from_millis(200));
            other.execute_batch("ROLLBACK").unwrap();
            first.join().unwrap().unwrap();
            second.join().unwrap().unwrap();
        });
    }

    #[test]
    fn refuses_a_newer_database() {
        let scratch = Scratch::new();
        scratch.store();
        scratch
            .direct()
            .execute_batch("PRAGMA user_version = 3")
            .unwrap();
        let before = fs::read(scratch.database()).unwrap();
        let error = Store::open(&scratch.database()).err().unwrap().to_string();
        assert!(error.contains("why.db"), "{error}");
        assert!(error.contains("newer why-installed"), "{error}");
        assert_eq!(fs::read(scratch.database()).unwrap(), before);
    }

    /// The tables as version 1 made them.
    const VERSION_1: &str = "
        CREATE TABLE installs (
            id INTEGER PRIMARY KEY,
            package TEXT NOT NULL,
            arch TEXT,
            version TEXT,
            time INTEGER,
            local_time TEXT,
            command TEXT,
            folder TEXT,
            uid INTEGER,
            automatic INTEGER CHECK (automatic IN (0, 1)),
            source TEXT NOT NULL CHECK (source IN ('apt_log', 'shell_history')),
            utc_offset INTEGER CHECK (utc_offset IS NULL OR time IS NOT NULL)
        ) STRICT;
        CREATE UNIQUE INDEX installs_logged ON installs (
            source,
            package,
            arch IS NULL, ifnull(arch, ''),
            local_time IS NULL, ifnull(local_time, ''),
            command IS NULL, ifnull(command, '')
        ) WHERE source = 'apt_log';
        CREATE UNIQUE INDEX installs_typed ON installs (package)
            WHERE source = 'shell_history';
        CREATE TABLE notes (
            package TEXT NOT NULL PRIMARY KEY,
            text TEXT NOT NULL,
            written INTEGER NOT NULL
        ) STRICT;
        PRAGMA application_id = 2003335473;
        PRAGMA user_version = 1;
    ";

    /// A version 1 database that holds an install of each source and a note.
    fn version_1(scratch: &Scratch) {
        fs::create_dir(scratch.0.join("data")).unwrap();
        let direct = scratch.direct();
        direct.execute_batch(VERSION_1).unwrap();
        direct
            .execute_batch(
                "INSERT INTO installs VALUES
                     (1, 'ripgrep', 'amd64', '1.0-1', 1000, '1970-01-01 00:16:40',
                      'apt install ripgrep', '/home/sam/web', 1000, 0, 'apt_log', 0),
                     (2, 'jq', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
                      'shell_history', NULL);
                 INSERT INTO notes VALUES ('ripgrep', 'for the lab', 5);",
            )
            .unwrap();
    }

    /// The install of `ripgrep` in [`version_1`].
    fn old_ripgrep() -> Install {
        Install {
            folder: Some("/home/sam/web".to_string()),
            uid: Some(1000),
            automatic: Some(false),
            utc_offset: Some(0),
            ..logged()
        }
    }

    fn user_version(scratch: &Scratch) -> i64 {
        scratch
            .direct()
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    }

    /// The name, type and place of each column.
    fn columns(connection: &Connection) -> Vec<String> {
        connection
            .prepare("SELECT name || ' ' || type FROM pragma_table_info('installs')")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn upgrades_a_version_1_database_and_keeps_what_it_holds() {
        let scratch = Scratch::new();
        version_1(&scratch);
        let store = scratch.store();
        assert_eq!(user_version(&scratch), 2);
        assert_eq!(
            store.diary().unwrap(),
            [old_ripgrep(), bare("jq", Source::ShellHistory)]
        );
        assert_eq!(
            store.note("ripgrep").unwrap().as_deref(),
            Some("for the lab")
        );
        let new = Scratch::new();
        new.store();
        assert_eq!(columns(&scratch.direct()), columns(&new.direct()));
        assert_eq!(user_version(&new), 2);
    }

    /// How many writes have been committed, from the database's header.
    fn commits(scratch: &Scratch) -> u32 {
        let header = fs::read(scratch.database()).unwrap();
        u32::from_be_bytes(header[24..28].try_into().unwrap())
    }

    /// The column and the version go in together. A kill between two commits
    /// would leave a version 1 database with the column, which no later run
    /// could upgrade.
    #[test]
    fn upgrades_in_one_transaction() {
        let scratch = Scratch::new();
        version_1(&scratch);
        let before = commits(&scratch);
        scratch.store();
        assert_eq!(user_version(&scratch), 2);
        assert_eq!(commits(&scratch), before + 1);
    }

    #[test]
    fn a_later_import_fills_in_whether_an_old_row_failed() {
        let scratch = Scratch::new();
        version_1(&scratch);
        let mut store = scratch.store();
        let failed = || Install {
            failed: Some(true),
            ..old_ripgrep()
        };
        assert_eq!(store.save(&[failed()]).unwrap(), 0);
        assert_eq!(store.history("ripgrep").unwrap(), [failed()]);
        let succeeded = Install {
            failed: Some(false),
            ..old_ripgrep()
        };
        assert_eq!(store.save(&[succeeded]).unwrap(), 0);
        assert_eq!(store.history("ripgrep").unwrap(), [failed()]);
    }

    /// Another program reads, so the upgrade cannot be committed.
    #[test]
    fn a_failed_upgrade_leaves_version_1_whole_and_readable() {
        let scratch = Scratch::new();
        version_1(&scratch);
        let other = scratch.direct();
        let before = fs::read(scratch.database()).unwrap();
        other
            .execute_batch("BEGIN; SELECT count(*) FROM installs")
            .unwrap();
        let mut store =
            Store::open_waiting(&scratch.database(), Duration::from_millis(100)).unwrap();
        assert_eq!(fs::read(scratch.database()).unwrap(), before);
        assert_eq!(store.history("ripgrep").unwrap(), [old_ripgrep()]);
        other.execute_batch("COMMIT").unwrap();
        // It stays as it was opened, and says why nothing can be saved.
        let error = store.save(&[logged()]).unwrap_err().to_string();
        assert!(error.contains("why.db"), "{error}");
        assert!(
            error.contains("could not be upgraded to database version 2: database is locked"),
            "{error}"
        );
        assert_eq!(user_version(&scratch), 1);
        scratch.store();
        assert_eq!(user_version(&scratch), 2);
    }

    #[test]
    fn upgrades_a_database_that_two_open_at_once() {
        let scratch = Scratch::new();
        version_1(&scratch);
        let path = scratch.database();
        // While this lock is held, both see version 1 and then wait.
        let other = scratch.direct();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let ready = Barrier::new(3);
        thread::scope(|scope| {
            let open = || {
                ready.wait();
                Store::open(&path).unwrap().save(&[logged()]).unwrap()
            };
            let first = scope.spawn(open);
            let second = scope.spawn(open);
            ready.wait();
            thread::sleep(Duration::from_millis(200));
            other.execute_batch("ROLLBACK").unwrap();
            assert_eq!(first.join().unwrap() + second.join().unwrap(), 0);
        });
        assert_eq!(user_version(&scratch), 2);
    }

    #[test]
    fn leaves_a_version_1_database_of_another_program_alone() {
        let scratch = Scratch::new();
        version_1(&scratch);
        scratch
            .direct()
            .execute_batch("PRAGMA application_id = 1234")
            .unwrap();
        let before = fs::read(scratch.database()).unwrap();
        assert!(Store::open(&scratch.database()).is_err());
        assert_eq!(fs::read(scratch.database()).unwrap(), before);
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn creates_private_folders_only() {
        let scratch = Scratch::new();
        let existing = scratch.0.join("existing");
        fs::create_dir(&existing).unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o755)).unwrap();
        Store::open(&existing.join("new/newer/why.db")).unwrap();
        assert_eq!(mode(&existing), 0o755);
        assert_eq!(mode(&existing.join("new")), 0o700);
        assert_eq!(mode(&existing.join("new/newer")), 0o700);
    }

    #[test]
    fn creates_a_private_database_in_an_open_folder() {
        let scratch = Scratch::new();
        let folder = scratch.0.join("data");
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        let mut store = scratch.store();
        store.save(&[logged()]).unwrap();
        assert_eq!(mode(&scratch.database()), 0o600);

        // The journal, which holds the same facts, is as private.
        let other = scratch.direct();
        other
            .execute_batch("BEGIN IMMEDIATE; DELETE FROM installs")
            .unwrap();
        assert_eq!(mode(&folder.join("why.db-journal")), 0o600);
    }

    #[test]
    fn leaves_the_mode_of_an_existing_database() {
        let scratch = Scratch::new();
        scratch.store();
        fs::set_permissions(scratch.database(), fs::Permissions::from_mode(0o640)).unwrap();
        scratch.store();
        assert_eq!(mode(&scratch.database()), 0o640);
    }

    #[test]
    fn leaves_the_database_of_another_program_alone() {
        for tables in [
            "CREATE TABLE songs (title TEXT)",
            "CREATE TABLE installs (title TEXT)",
        ] {
            let scratch = Scratch::new();
            fs::create_dir(scratch.0.join("data")).unwrap();
            scratch.direct().execute_batch(tables).unwrap();
            let before = fs::read(scratch.database()).unwrap();
            let error = Store::open(&scratch.database()).err().unwrap().to_string();
            assert_eq!(
                error,
                format!(
                    "cannot use the database {}: it is not a why-installed database",
                    scratch.database().display()
                ),
                "{tables}"
            );
            assert_eq!(fs::read(scratch.database()).unwrap(), before, "{tables}");
        }
    }

    #[test]
    fn marks_the_database_as_its_own() {
        let scratch = Scratch::new();
        scratch.store();
        let id: i64 = scratch
            .direct()
            .query_row("PRAGMA application_id", [], |row| row.get(0))
            .unwrap();
        assert_eq!(id, 0x7768_7931);
    }

    #[test]
    fn leaves_a_marked_database_of_another_program_alone() {
        // Ours is version 1, and another program's may be any, or have none.
        for set_up in [
            "PRAGMA user_version = 1",
            "PRAGMA user_version = 1; CREATE TABLE installs (title TEXT)",
            "PRAGMA user_version = 2; CREATE TABLE songs (title TEXT)",
            "PRAGMA user_version = 99; PRAGMA application_id = 1234",
            "PRAGMA application_id = 1234",
        ] {
            let scratch = Scratch::new();
            fs::create_dir(scratch.0.join("data")).unwrap();
            scratch.direct().execute_batch(set_up).unwrap();
            let before = fs::read(scratch.database()).unwrap();
            let error = Store::open(&scratch.database()).err().unwrap().to_string();
            assert_eq!(
                error,
                format!(
                    "cannot use the database {}: it is not a why-installed database",
                    scratch.database().display()
                ),
                "{set_up}"
            );
            assert_eq!(fs::read(scratch.database()).unwrap(), before, "{set_up}");
        }
    }

    #[test]
    fn refuses_a_link_to_a_file_that_is_not_there() {
        let scratch = Scratch::new();
        fs::create_dir(scratch.0.join("data")).unwrap();
        let target = scratch.0.join("elsewhere.db");
        // Both ways of writing where a link points.
        for written in [target.clone(), PathBuf::from("../elsewhere.db")] {
            symlink(&written, scratch.database()).unwrap();
            let error = Store::open(&scratch.database()).err().unwrap().to_string();
            assert!(error.contains("why.db"), "{error}");
            assert!(
                error.contains("symbolic link to a file that does not exist"),
                "{error}"
            );
            assert!(!target.exists(), "{}", written.display());
            fs::remove_file(scratch.database()).unwrap();
        }
    }

    #[test]
    fn opens_a_database_through_a_link() {
        let scratch = Scratch::new();
        scratch.store().set_note("jq", "kept elsewhere").unwrap();
        let link = scratch.0.join("link.db");
        symlink(scratch.database(), &link).unwrap();
        let store = Store::open(&link).unwrap();
        assert_eq!(store.note("jq").unwrap().as_deref(), Some("kept elsewhere"));
    }

    #[test]
    fn names_the_folder_it_cannot_create() {
        let scratch = Scratch::new();
        let file = scratch.0.join("file");
        fs::write(&file, "").unwrap();
        let error = Store::open(&file.join("why.db")).err().unwrap().to_string();
        assert!(error.starts_with("cannot use "), "{error}");
        assert!(error.contains(&file.display().to_string()), "{error}");
    }

    #[test]
    fn rejects_what_is_not_a_time() {
        let scratch = Scratch::new();
        let store = scratch.store();
        for text in [
            "nonsense",
            "",
            "now",
            "2460000",
            "2026-02-30 10:20:30",
            "2026-03-14 24:00:00",
            "2026-03-14",
            "2026-03-14 10:20",
            "2026-03-14T10:20:30",
            "2026-03-14  10:20:30",
            "2026-03-14 10:20:30 ",
            "2026-03-14 10:20:30Z",
            "2026-03-14 10:20:30.5",
            // A signed year is not the shape either.
            "-0001-01-01 12:00:00",
        ] {
            assert_eq!(store.to_epoch(text).unwrap(), None, "{text:?}");
        }
    }

    /// What another computer would have shown, whatever this one's zone is.
    #[test]
    fn reads_a_time_as_utc() {
        let scratch = Scratch::new();
        let store = scratch.store();
        let as_utc = |text: &str| store.read_as_utc(text).unwrap();
        assert_eq!(as_utc("1970-01-01 00:16:40"), Some(1_000));
        // A time that New York's clocks skip.
        assert_eq!(as_utc("2026-03-08 02:30:00"), Some(1_772_937_000));
        for text in [
            "now",
            "2460000",
            "2026-02-30 10:20:30",
            "2026-03-14 10:20",
            "",
        ] {
            assert_eq!(as_utc(text), None, "{text:?}");
        }
    }

    #[test]
    fn refuses_to_invent_a_local_time() {
        let scratch = Scratch::new();
        let store = scratch.store();
        for epoch in [i64::MIN, i64::MAX] {
            assert_eq!(store.to_local(epoch).unwrap(), None, "{epoch}");
        }
    }

    /// The time zone cannot be changed inside a test, so the test runs itself
    /// again with `TZ` set. The rules are New York's, spelled out because the
    /// image has no time zone files.
    #[test]
    fn converts_local_time() {
        const CHILD: &str = "WHY_INSTALLED_TEST_IN_NEW_YORK";
        if std::env::var_os(CHILD).is_none() {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "store::tests::converts_local_time"])
                .env("TZ", "EST5EDT,M3.2.0,M11.1.0")
                .env(CHILD, "1")
                .output()
                .unwrap();
            let printed = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{printed}");
            assert!(printed.contains("1 passed"), "{printed}");
            return;
        }
        let scratch = Scratch::new();
        let store = scratch.store();
        for (text, epoch, shown) in [
            ("2026-03-14 10:20:30", 1_773_498_030, "2026-03-14 10:20"),
            ("2026-01-14 10:20:30", 1_768_404_030, "2026-01-14 10:20"),
        ] {
            assert_eq!(store.to_epoch(text).unwrap(), Some(epoch));
            assert_eq!(store.to_local(epoch).unwrap().as_deref(), Some(shown));
        }
        assert_eq!(store.to_epoch("nonsense").unwrap(), None);
        // The clocks skip this hour.
        assert_eq!(store.to_epoch("2026-03-08 02:30:00").unwrap(), None);
    }
}
