use crate::scan::{self, Stamp};
use cap_std::fs::Dir;
use rusqlite::{Connection, OpenFlags};
use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const MAX_SNAPSHOT_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug)]
pub(super) enum SnapshotError {
    Unavailable,
    Changed,
    Limit,
}

impl From<io::Error> for SnapshotError {
    fn from(err: io::Error) -> Self {
        if err.kind() == io::ErrorKind::NotFound {
            Self::Changed
        } else {
            Self::Unavailable
        }
    }
}

fn sidecar(name: &OsStr, suffix: &str) -> OsString {
    let mut name = name.to_owned();
    name.push(suffix);
    name
}

pub(super) struct Source {
    pub dir: Dir,
    pub name: OsString,
}

impl Source {
    pub fn from_path(path: &Path) -> Result<Self, SnapshotError> {
        Ok(Self {
            dir: scan::ambient_root(path.parent().ok_or(SnapshotError::Unavailable)?)?,
            name: path
                .file_name()
                .ok_or(SnapshotError::Unavailable)?
                .to_owned(),
        })
    }

    pub fn fingerprint(&self) -> Result<Fingerprint, SnapshotError> {
        let db = Stamp::at(&self.dir, &self.name)?.ok_or(SnapshotError::Changed)?;
        let wal = Stamp::at(&self.dir, &sidecar(&self.name, "-wal"))?;
        let journal = Stamp::at(&self.dir, &sidecar(&self.name, "-journal"))?;
        Ok(Fingerprint { db, wal, journal })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Fingerprint {
    pub db: Stamp,
    pub wal: Option<Stamp>,
    journal: Option<Stamp>,
}

impl Fingerprint {
    pub fn modified(self) -> std::time::SystemTime {
        self.wal
            .map_or(self.db.modified, |wal| wal.modified.max(self.db.modified))
    }
}

#[cfg(unix)]
fn private_snapshot_dir() -> io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;

    tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
}

#[cfg(windows)]
fn private_snapshot_dir() -> io::Result<tempfile::TempDir> {
    // Inherit the current user's LocalAppData ACL, not a potentially shared TEMP.
    let root = dirs::data_local_dir().ok_or(io::ErrorKind::NotFound)?;
    tempfile::tempdir_in(root)
}

#[cfg(not(any(unix, windows)))]
fn private_snapshot_dir() -> io::Result<tempfile::TempDir> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Only SQLite's private copy may create a WAL index or acquire SQLite locks.
/// Pending rollback journals are not recoverable by a read-only source scan.
pub(super) fn read<T>(
    source: &Source,
    bytes_left: &mut u64,
    mut after_copy: impl FnMut(),
    mut read: impl FnMut(&Connection) -> rusqlite::Result<T>,
) -> Result<(Fingerprint, T), SnapshotError> {
    for _ in 0..2 {
        let before = match source.fingerprint() {
            Ok(before) => before,
            Err(SnapshotError::Changed) => continue,
            Err(err) => return Err(err),
        };
        if before.journal.is_some_and(|j| j.len != 0) || before.db.len == 0 {
            return Err(SnapshotError::Unavailable);
        }
        let size = before
            .db
            .len
            .saturating_add(before.wal.map_or(0, |wal| wal.len));
        if size > MAX_SNAPSHOT_BYTES || size > *bytes_left {
            return Err(SnapshotError::Limit);
        }
        let temp = private_snapshot_dir()?;
        let db = temp.path().join("conversation.db");
        let copied = (|| {
            copy(source, &source.name, before.db, &db, bytes_left)?;
            if let Some(wal) = before.wal {
                copy(
                    source,
                    &sidecar(&source.name, "-wal"),
                    wal,
                    &wal_path_for(&db),
                    bytes_left,
                )?;
            }
            Ok(())
        })();
        after_copy();
        // Even a successful copy is unusable after a concurrent checkpoint,
        // replacement, WAL append, or journal creation.
        if matches!(copied, Err(SnapshotError::Changed))
            || !matches!(source.fingerprint(), Ok(now) if now == before)
        {
            continue;
        }
        copied?;
        let data = {
            let conn = Connection::open_with_flags(
                &db,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|_| SnapshotError::Unavailable)?;
            conn.busy_timeout(Duration::from_millis(200))
                .map_err(|_| SnapshotError::Unavailable)?;
            conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")
                .map_err(|_| SnapshotError::Unavailable)?;
            read(&conn).map_err(|_| SnapshotError::Unavailable)?
        };
        return Ok((before, data));
    }
    Err(SnapshotError::Changed)
}

fn copy(
    source: &Source,
    name: &OsStr,
    expected: Stamp,
    dest: &Path,
    bytes_left: &mut u64,
) -> Result<(), SnapshotError> {
    let handle = scan::open_file(&source.dir, name)?;
    if Stamp::file(&handle.metadata()?)? != expected {
        return Err(SnapshotError::Changed);
    }
    let file = handle.into_std();
    let mut meter = scan::Metered {
        file,
        left: bytes_left,
    };
    // Clip at the prechecked size, even if the writer extends the original.
    // The handle stamp and enclosing fingerprint both get checked again.
    let mut output = OpenOptions::new();
    output.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        output.mode(0o600);
    }
    let n = io::copy(
        &mut (&mut meter).take(expected.len),
        &mut output.open(dest)?,
    )?;
    if n != expected.len || Stamp::at(&source.dir, name)? != Some(expected) {
        return Err(SnapshotError::Changed);
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn snapshot_keeps_history_private_while_open() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("session.db");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE sample (value INTEGER); INSERT INTO sample VALUES (42);")
            .unwrap();
        let source = Source::from_path(&path).unwrap();
        let mut bytes_left = MAX_SNAPSHOT_BYTES;
        let (_, value) = read(
            &source,
            &mut bytes_left,
            || {},
            |conn| {
                let db = Path::new(conn.path().unwrap());
                for path in [
                    db.parent().unwrap().to_path_buf(),
                    db.to_owned(),
                    wal_path_for(db),
                ] {
                    let mode = path.metadata().unwrap().permissions().mode() & 0o777;
                    assert_eq!(mode & 0o077, 0, "snapshot entry has mode {mode:o}");
                }
                conn.query_row("SELECT value FROM sample", [], |row| row.get::<_, i64>(0))
            },
        )
        .unwrap();
        assert_eq!(value, 42);
    }
}

pub(super) fn wal_path_for(path: &Path) -> PathBuf {
    PathBuf::from(sidecar(path.as_os_str(), "-wal"))
}

// Legacy fast date prefilter. The actual loader checks a stronger fingerprint.
pub fn effective_db_mtime_ms(path: &Path) -> i64 {
    [path.to_owned(), wal_path_for(path)]
        .iter()
        .filter_map(|p| {
            p.metadata()
                .ok()?
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis() as i64)
        })
        .max()
        .unwrap_or(0)
}
