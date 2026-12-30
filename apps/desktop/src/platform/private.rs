use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

pub struct Directory {
    pub path: PathBuf,
    _handle: File,
}

impl Directory {
    pub fn open(path: PathBuf) -> io::Result<Self> {
        let handle = secure(&path)?;
        Ok(Self {
            path,
            _handle: handle,
        })
    }

    pub fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        match load(&self.path.join(name)) {
            Ok(data) => Ok(Some(data)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn write(&self, name: &str, data: &[u8]) -> io::Result<()> {
        if data.len() as u64 > MAX {
            return Err(io::ErrorKind::InvalidData.into());
        }
        save(&self.path, name, data)
    }

    pub fn lock(&self) -> io::Result<File> {
        if self.read("desktop.lock")?.is_none() {
            self.write("desktop.lock", b"")?;
        }
        let file = File::options()
            .read(true)
            .write(true)
            .open(self.path.join("desktop.lock"))?;
        file.try_lock()?;
        Ok(file)
    }
}

const MAX: u64 = 64 * 1024 * 1024;

#[cfg(windows)]
use checklist_client_session::win32::dacl::{
    create_private_dir as secure, read_private_file, write_private_file as save,
};

#[cfg(windows)]
fn load(path: &Path) -> io::Result<Vec<u8>> {
    read_private_file(path, MAX)
}

#[cfg(unix)]
fn secure(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)?;
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = dir.metadata()?;
    // SAFETY: geteuid has no preconditions.
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o777 != 0o700 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(dir)
}

#[cfg(unix)]
fn load(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    // SAFETY: geteuid has no preconditions.
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.mode() & 0o777 != 0o600
        || meta.uid() != unsafe { libc::geteuid() }
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut bytes = Vec::new();
    file.take(MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

#[cfg(unix)]
fn save(dir: &Path, name: &str, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let temp = dir.join(format!(".{}", uuid::Uuid::new_v4()));
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    file.write_all(data)?;
    file.sync_all()?;
    std::fs::rename(temp, dir.join(name))?;
    File::open(dir)?.sync_all()
}
