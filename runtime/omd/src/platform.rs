//! The file, path and process calls that differ between Unix and Windows; callers use only these names.

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;
use std::time::SystemTime;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

fn store_busy() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "store_busy: another session is writing this data; try again",
    )
}

/// Device, file id, length, then modification and change time as seconds and nanoseconds.
pub type FileStamp = (u64, u128, u64, i64, i64, i64, i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    File,
    Directory,
    Symlink,
    Other,
}

impl From<fs::FileType> for FileKind {
    fn from(kind: fs::FileType) -> Self {
        if kind.is_symlink() {
            Self::Symlink
        } else if kind.is_dir() {
            Self::Directory
        } else if kind.is_file() {
            Self::File
        } else {
            Self::Other
        }
    }
}

/// What a file is and when it last changed; equal values mean nothing replaced or edited it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStatus {
    pub kind: FileKind,
    pub stamp: FileStamp,
    pub(crate) links: u64,
    pub(crate) mode: u32,
}

impl FileStatus {
    pub fn is_file(&self) -> bool {
        self.kind == FileKind::File
    }

    pub fn is_dir(&self) -> bool {
        self.kind == FileKind::Directory
    }

    pub fn is_symlink(&self) -> bool {
        self.kind == FileKind::Symlink
    }

    pub fn size(&self) -> u64 {
        self.stamp.2
    }

    pub fn modified(&self) -> SystemTime {
        let (seconds, nanoseconds) = (self.stamp.3, self.stamp.4);
        let whole = Duration::from_secs(seconds.unsigned_abs());
        let base = if seconds < 0 {
            SystemTime::UNIX_EPOCH.checked_sub(whole)
        } else {
            SystemTime::UNIX_EPOCH.checked_add(whole)
        };
        base.and_then(|base| base.checked_add(Duration::from_nanos(nanoseconds as u64)))
            .unwrap_or(SystemTime::UNIX_EPOCH)
    }
}

/// The stamp of what `path` names, without following a final link.
pub fn file_stamp(path: &Path) -> io::Result<FileStamp> {
    FileStatus::at(path).map(|status| status.stamp)
}

/// A program name without a folder, drive or stream.
pub(crate) fn bare_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(SEPARATORS) && !name.contains('\0')
}

/// Whether a manifest may list `value` as an absolute path; one from another system is valid and never matches.
pub(crate) fn listed_absolute(value: &str) -> bool {
    let path = Path::new(value);
    (path.is_absolute() || value.starts_with('/'))
        && path
            .components()
            .all(|part| !matches!(part, std::path::Component::ParentDir))
}

#[cfg(all(test, unix))]
mod tests {
    use super::shell_quote;

    #[test]
    fn shell_quote_leaves_plain_paths_and_quotes_the_rest() {
        assert_eq!(shell_quote("/Users/me/.omd/store"), "/Users/me/.omd/store");
        assert_eq!(shell_quote("/Users/me/My Store"), "'/Users/me/My Store'");
        assert_eq!(shell_quote("/tmp/it's"), "'/tmp/it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }
}
