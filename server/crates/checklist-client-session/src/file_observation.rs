//! Platform-generic file observation and race-window checks for source capture.

use std::{fs::File, io, time::{SystemTime, UNIX_EPOCH}};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileObservation {
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub mode: u32,
    pub links: u64,
    pub kind: EntryKind,
    pub mtime: (i64, i64),
    pub ctime: (i64, i64),
}

impl FileObservation {
    pub fn kind(&self) -> EntryKind {
        self.kind
    }

    pub fn is_executable(&self) -> bool {
        #[cfg(unix)]
        {
            self.mode & 0o111 != 0
        }
        #[cfg(windows)]
        {
            false
        }
    }

    pub fn from_file(file: &File) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self::from_unix_metadata(&file.metadata()?))
        }
        #[cfg(windows)]
        {
            Ok(Self::from_win_info(crate::win32::fs::file_info(file)?))
        }
    }

    #[cfg(unix)]
    fn from_unix_metadata(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        let kind = match metadata.mode() & (libc_mode_mask()) {
            0o100000 => EntryKind::File,
            0o040000 => EntryKind::Directory,
            0o120000 => EntryKind::Symlink,
            _ => EntryKind::Other,
        };
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            mode: metadata.mode(),
            links: metadata.nlink(),
            kind,
            mtime: (metadata.mtime(), metadata.mtime_nsec()),
            ctime: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    #[cfg(windows)]
    pub fn from_win_info(info: crate::win32::fs::WinFileInfo) -> Self {
        let kind = if info.is_symlink() {
            EntryKind::Symlink
        } else if info.is_dir() {
            EntryKind::Directory
        } else if info.is_regular_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        Self {
            device: info.volume_serial,
            inode: info.file_index,
            size: info.size,
            mode: info.attributes,
            links: info.links,
            kind,
            mtime: info.mtime,
            ctime: info.ctime,
        }
    }

    pub fn is_racy(&self, pass_start: SystemTime, verify_now: SystemTime) -> bool {
        let Some(start) = unix_nanos(pass_start) else {
            return true;
        };
        let Some(now) = unix_nanos(verify_now) else {
            return true;
        };
        if now < start {
            return true;
        }
        // Filesystem coarse timer ticks can share a timestamp with writes right
        // before capture began; re-hash any entry touched within 1s of start or in the future.
        let cutoff = start.saturating_sub(1_000_000_000);
        let mtime = timestamp_nanos(self.mtime);
        let ctime = timestamp_nanos(self.ctime);
        mtime >= cutoff || ctime >= cutoff || mtime > now || ctime > now
    }
}

#[cfg(unix)]
impl From<&std::fs::Metadata> for FileObservation {
    fn from(metadata: &std::fs::Metadata) -> Self {
        Self::from_unix_metadata(metadata)
    }
}

#[cfg(unix)]
const fn libc_mode_mask() -> u32 {
    0o170000
}

fn unix_nanos(time: SystemTime) -> Option<i128> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_nanos() as i128)
}

fn timestamp_nanos((secs, nanos): (i64, i64)) -> i128 {
    i128::from(secs)
        .saturating_mul(1_000_000_000)
        .saturating_add(i128::from(nanos))
}
