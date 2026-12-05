use crate::scan::{self, Stamp};
use cap_std::fs::Dir;
use rusqlite::{Connection, OpenFlags};
use std::ffi::{OsStr, OsString};
use std::fs::File;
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
        let temp = tempfile::tempdir()?;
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
    let n = io::copy(
        &mut (&mut meter).take(expected.len),
        &mut File::create(dest)?,
    )?;
    if n != expected.len || Stamp::at(&source.dir, name)? != Some(expected) {
        return Err(SnapshotError::Changed);
    }
    Ok(())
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
