use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, Metadata, OpenOptions},
};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufRead, Read};
use std::path::{Component, Path};
use std::time::SystemTime;

pub(crate) const MAX_TURNS: usize = 250_000;
pub(crate) const MAX_ROW_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_LABEL_BYTES: usize = 512;

pub(crate) fn bounded_label(value: &str) -> Option<&str> {
    (!value.trim().is_empty() && value.len() <= MAX_LABEL_BYTES).then_some(value)
}
const MAX_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;

pub(crate) struct ScanBudget {
    pub bytes: u64,
    pub entries: usize,
    pub turns: usize,
}

impl Default for ScanBudget {
    fn default() -> Self {
        Self {
            bytes: MAX_BYTES,
            entries: MAX_ENTRIES,
            turns: MAX_TURNS,
        }
    }
}

pub(crate) fn limit() -> io::Error {
    io::Error::other("local usage scan limit reached")
}

pub(crate) fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unexpected local usage file")
}

pub(crate) fn ambient_root(path: &Path) -> io::Result<Dir> {
    if !path.is_absolute() {
        return Err(invalid());
    }
    Dir::open_ambient_dir(path, ambient_authority())
}

/// Each step is relative to the directory just opened, never to a reconstructed
/// ambient path. A link inserted after discovery cannot change the scan root.
pub(crate) fn subdir(root: &Dir, path: &Path) -> io::Result<Dir> {
    let mut dir = root.try_clone()?;
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err(invalid());
        };
        dir = child_dir(&dir, name)?;
    }
    Ok(dir)
}

pub(crate) fn child_dir(dir: &Dir, name: &OsStr) -> io::Result<Dir> {
    let next = dir.open_dir_nofollow(name)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let handle = next.into_std_file();
        if handle.metadata()?.file_attributes() & 0x400 != 0 {
            return Err(invalid());
        }
        return Ok(Dir::from_std_file(handle));
    }
    #[cfg(not(windows))]
    Ok(next)
}

pub(crate) fn open_file(dir: &Dir, name: &OsStr) -> io::Result<cap_std::fs::File> {
    // Precheck avoids opening devices or FIFOs in the ordinary case; the same
    // handle is checked again after a non-blocking, no-follow open.
    if !dir.symlink_metadata(name)?.is_file() {
        return Err(invalid());
    }
    let mut opts = OpenOptions::new();
    opts.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = dir.open_with(name, &opts)?;
    if !file.metadata()?.is_file() {
        return Err(invalid());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if file.try_clone()?.into_std().metadata()?.file_attributes() & 0x400 != 0 {
            return Err(invalid());
        }
    }
    Ok(file)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Stamp {
    pub modified: SystemTime,
    pub len: u64,
    dev: u64,
    ino: u64,
}

impl Stamp {
    pub fn file(meta: &Metadata) -> io::Result<Self> {
        if !meta.is_file() {
            return Err(invalid());
        }
        Ok(Self {
            modified: meta.modified()?.into_std(),
            len: meta.len(),
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    pub fn at(dir: &Dir, name: &OsStr) -> io::Result<Option<Self>> {
        match dir.symlink_metadata(name) {
            Ok(meta) => Ok(Some(Self::file(&meta)?)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }
}

/// Charge physical reads rather than trusting metadata lengths on growing files.
pub(crate) struct Metered<'a> {
    pub file: File,
    pub left: &'a mut u64,
}

impl Read for Metered<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if *self.left == 0 {
            return Err(limit());
        }
        let n = (*self.left).min(buf.len() as u64) as usize;
        let n = self.file.read(&mut buf[..n])?;
        *self.left -= n as u64;
        Ok(n)
    }
}

pub(crate) enum Row {
    End,
    Data,
    Oversize,
}

/// Oversized rows are discarded through the next LF without growing the buffer.
pub(crate) fn read_row(reader: &mut impl BufRead, row: &mut Vec<u8>) -> io::Result<Row> {
    row.clear();
    let mut oversize = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if oversize {
                Row::Oversize
            } else if row.is_empty() {
                Row::End
            } else {
                Row::Data
            });
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let n = newline.unwrap_or(available.len());
        if !oversize && row.len() + n <= MAX_ROW_BYTES {
            row.extend_from_slice(&available[..n]);
        } else {
            oversize = true;
        }
        reader.consume(n + usize::from(newline.is_some()));
        if newline.is_some() {
            return Ok(if oversize { Row::Oversize } else { Row::Data });
        }
    }
}
