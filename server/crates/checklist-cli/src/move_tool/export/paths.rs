use super::{Result, refusal};
use ring::digest::{Context, SHA256};
use std::{
    ffi::{CStr, CString, OsStr},
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::Path,
};

pub(super) fn parts(relative: &str) -> Result<Vec<CString>> {
    parse(relative.as_bytes())
}

fn parse(bytes: &[u8]) -> Result<Vec<CString>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    bytes
        .split(|b| *b == b'/')
        .map(|part| {
            if part.is_empty() || part == b"." || part == b".." || part.len() > 255 {
                return Err(refusal("unsafe path component"));
            }
            CString::new(part).map_err(|_| refusal("unsafe path component"))
        })
        .collect()
}

fn absolute(path: &Path) -> Result<Vec<CString>> {
    let bytes = path.as_os_str().as_bytes();
    if let Some(rest) = bytes.strip_prefix(b"/") {
        return parse(rest);
    }
    let mut parent = absolute(&std::env::current_dir()?)?;
    parent.extend(parse(bytes)?);
    Ok(parent)
}

type Id = (u64, u64);

fn identity(file: &File) -> Result<Id> {
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    id: Id,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

pub(super) fn stamp(file: &File) -> Result<Stamp> {
    let m = file.metadata()?;
    Ok(Stamp {
        id: (m.dev(), m.ino()),
        size: m.len(),
        mtime: (m.mtime(), m.mtime_nsec()),
        ctime: (m.ctime(), m.ctime_nsec()),
    })
}

pub(super) struct Directory {
    file: File,
    names: Vec<CString>,
    chain: Vec<Id>,
}

const READ_DIR: i32 = libc::O_RDONLY | libc::O_DIRECTORY;
const SAFE_OPEN: i32 = libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;

impl Directory {
    pub(super) fn open(path: &Path) -> Result<Self> {
        Self::walk(absolute(path)?)
    }

    fn walk(names: Vec<CString>) -> Result<Self> {
        let raw = unsafe { libc::open(c"/".as_ptr(), READ_DIR | SAFE_OPEN) };
        let mut file = owned(raw)?;
        let mut chain = vec![identity(&file)?];
        for name in &names {
            file = open_at(&file, name, READ_DIR, 0)?;
            chain.push(identity(&file)?);
        }
        Ok(Self { file, names, chain })
    }

    fn descend(&self, names: &[CString]) -> Result<Self> {
        let mut names_out = self.names.clone();
        let mut chain = self.chain.clone();
        let mut file = self.file.try_clone()?;
        for name in names {
            file = open_at(&file, name, READ_DIR, 0)?;
            names_out.push(name.clone());
            chain.push(identity(&file)?);
        }
        Ok(Self {
            file,
            names: names_out,
            chain,
        })
    }

    pub(super) fn check(&self) -> Result<()> {
        if Self::walk(self.names.clone())?.chain != self.chain {
            return Err(refusal("directory descriptor chain changed"));
        }
        Ok(())
    }

    pub(super) fn inside(&self, other: &Self) -> bool {
        other.chain.last().is_some_and(|id| self.chain.contains(id))
    }

    pub(super) fn regular(&self, relative: &str) -> Result<Pinned> {
        let mut names = parts(relative)?;
        let leaf = names.pop().ok_or_else(|| refusal("empty file path"))?;
        let parent = self.descend(&names)?;
        Pinned::open(parent, leaf)
    }

    pub(super) fn distinct_file(path: &Path, source: &Self) -> Result<Pinned> {
        let (parent, leaf) = separate(path, source)?;
        Pinned::open(parent, leaf)
    }

    pub(super) fn new_output(path: &Path, source: &Self) -> Result<Self> {
        let (parent, leaf) = separate(path, source)?;
        parent.mkdir(&leaf)?;
        let result = parent.descend(&[leaf])?;
        if result.inside(source) {
            return Err(refusal("output cannot be inside the capture"));
        }
        result.check()?;
        Ok(result)
    }

    pub(super) fn subdir(&self, name: &CStr) -> Result<Self> {
        self.mkdir(name)?;
        self.descend(&[name.to_owned()])
    }

    fn mkdir(&self, name: &CStr) -> Result<()> {
        self.check()?;
        call(unsafe { libc::mkdirat(self.file.as_raw_fd(), name.as_ptr(), 0o700) })
    }

    pub(super) fn create(&self, name: &CStr) -> Result<File> {
        self.check()?;
        Ok(open_at(
            &self.file,
            name,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?)
    }

    pub(super) fn publish_manifest(&self, pending: &CStr) -> Result<()> {
        self.check()?;
        call(unsafe {
            libc::renameat(
                self.file.as_raw_fd(),
                pending.as_ptr(),
                self.file.as_raw_fd(),
                c"manifest.json".as_ptr(),
            )
        })?;
        self.sync()
    }

    pub(super) fn sync(&self) -> Result<()> {
        // Directory synchronization is required on Linux. Darwin returns
        // EINVAL for fsync on directories on filesystems without that support.
        match self.file.sync_all() {
            Err(e) if cfg!(target_os = "macos") && e.raw_os_error() == Some(libc::EINVAL) => Ok(()),
            result => Ok(result?),
        }
    }

    pub(super) fn absent(&self, name: &CStr) -> Result<()> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        let code = unsafe {
            libc::fstatat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if code == 0 {
            return Err(refusal("capture has a SQLite journal or sidecar"));
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(error.into())
        }
    }

    pub(super) fn link(&self, relative: &str, expected: &[u8]) -> Result<Vec<u8>> {
        let mut names = parts(relative)?;
        let leaf = names.pop().ok_or_else(|| refusal("empty link path"))?;
        let parent = self.descend(&names)?;
        parent.check()?;
        let before = link_bytes(&parent.file, &leaf, expected.len())?;
        if before != expected {
            return Err(refusal("captured link text differs from the manifest"));
        }
        parent.check()?;
        if before != link_bytes(&parent.file, &leaf, expected.len())? {
            return Err(refusal("captured link changed"));
        }
        Ok(before)
    }
}

fn separate(path: &Path, source: &Directory) -> Result<(Directory, CString)> {
    let mut names = absolute(path)?;
    let basename = names
        .pop()
        .ok_or_else(|| refusal("expected a child path"))?;
    let parent = Directory::walk(names)?;
    if parent.inside(source) {
        return Err(refusal("path must be outside the capture"));
    }
    Ok((parent, basename))
}

pub(super) struct Pinned {
    pub(super) file: File,
    parent: Directory,
    leaf: CString,
    stamp: Stamp,
}

impl Pinned {
    fn open(parent: Directory, leaf: CString) -> Result<Self> {
        let file = open_at(&parent.file, &leaf, libc::O_RDONLY, 0)?;
        if !file.metadata()?.is_file() {
            return Err(refusal("capture entry must be a regular file"));
        }
        let stamp = stamp(&file)?;
        Ok(Self {
            file,
            parent,
            leaf,
            stamp,
        })
    }

    pub(super) fn check(&self) -> Result<()> {
        self.parent.check()?;
        let current = open_at(&self.parent.file, &self.leaf, libc::O_RDONLY, 0)?;
        if !current.metadata()?.is_file()
            || stamp(&current)? != self.stamp
            || stamp(&self.file)? != self.stamp
        {
            return Err(refusal("verified file or descriptor changed"));
        }
        Ok(())
    }

    pub(super) fn lock(&self) -> Result<()> {
        if unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
            return Err(refusal("cannot acquire the source fence read lock"));
        }
        Ok(())
    }

    pub(super) fn bounded(&self, limit: u64) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        (&self.file).take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(refusal("capture document exceeds its byte bound"));
        }
        self.check()?;
        Ok(bytes)
    }
}

fn open_at(parent: &File, path: &CStr, flags: i32, mode: libc::mode_t) -> io::Result<File> {
    let raw = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            path.as_ptr(),
            flags | SAFE_OPEN,
            mode as libc::c_uint,
        )
    };
    owned(raw)
}

fn owned(raw: i32) -> io::Result<File> {
    if raw < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(raw) })
    }
}

fn call(code: i32) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error().into())
    }
}

fn link_bytes(dir: &File, name: &CStr, size: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![0; size + 1];
    let n = unsafe {
        libc::readlinkat(
            dir.as_raw_fd(),
            name.as_ptr(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
        )
    };
    if n != size as isize {
        return Err(refusal("captured link has unexpected type or size"));
    }
    bytes.truncate(size);
    Ok(bytes)
}

pub(super) fn c_name(name: impl AsRef<OsStr>) -> Result<CString> {
    Ok(CString::new(name.as_ref().as_bytes())?)
}

pub(super) fn hash_stream(
    mut source: impl Read,
    mut dest: impl Write,
    size: u64,
) -> Result<String> {
    let mut hash = Context::new(&SHA256);
    let mut buffer = vec![0_u8; 128 * 1024];
    let mut copied = 0_u64;
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        copied = copied
            .checked_add(n as u64)
            .ok_or_else(|| refusal("source byte count overflow"))?;
        if copied > size {
            return Err(refusal("source byte count exceeds the manifest"));
        }
        hash.update(&buffer[..n]);
        dest.write_all(&buffer[..n])?;
    }
    if copied != size {
        return Err(refusal("source byte count differs from the manifest"));
    }
    Ok(super::hex(hash.finish().as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn pinned_file_rejects_a_replaced_ancestor_with_a_hard_link_to_the_same_inode() {
        let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        let root = exe
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("move-export-fixtures")
            .join(uuid::Uuid::new_v4().to_string());
        let ancestor = root.join("ancestor");
        let previous = root.join("previous");
        fs::create_dir_all(&ancestor).unwrap();
        fs::write(ancestor.join("item"), b"pinned bytes").unwrap();
        let pinned = Directory::open(&root)
            .unwrap()
            .regular("ancestor/item")
            .unwrap();
        fs::rename(&ancestor, &previous).unwrap();
        fs::create_dir(&ancestor).unwrap();
        fs::hard_link(previous.join("item"), ancestor.join("item")).unwrap();
        assert_eq!(
            hash_stream(&pinned.file, io::sink(), 12).unwrap(),
            super::super::sha256(b"pinned bytes")
        );
        assert!(
            pinned
                .check()
                .unwrap_err()
                .to_string()
                .contains("descriptor chain changed")
        );
    }
}
