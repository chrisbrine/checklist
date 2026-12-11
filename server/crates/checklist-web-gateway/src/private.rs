use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use crate::{Failure, Result};

pub(crate) struct Volume {
    dir: PathBuf,
    directory: File,
    _lock: File,
}

impl Volume {
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self {
            dir: PathBuf::new(),
            directory: File::open("/dev/null").unwrap(),
            _lock: File::open("/dev/null").unwrap(),
        }
    }

    pub(crate) fn open(dir: &Path) -> Result<Self> {
        if let Err(error) = DirBuilder::new().mode(0o700).create(dir)
            && error.kind() != ErrorKind::AlreadyExists
        {
            return Err(Failure("cannot create private state directory"));
        }
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(dir)
            .map_err(|_| Failure("cannot open private state directory"))?;
        check_mode(&directory, 0o700)?;
        let lock = create_or_open_lock(&dir.join("gateway.lock"))?;
        lock.try_lock()
            .map_err(|_| Failure("gateway state is already in use"))?;
        Ok(Self {
            dir: dir.to_owned(),
            directory,
            _lock: lock,
        })
    }

    pub(crate) fn load(&self, name: &str, limit: u64) -> Result<Option<Vec<u8>>> {
        open_private(&self.dir.join(name))?
            .map(|file| read_bounded(file, limit))
            .transpose()
    }

    pub(crate) fn replace(&self, name: &str, bytes: &[u8]) -> Result<()> {
        let temp = self.dir.join(format!(".incoming-{}", uuid::Uuid::new_v4()));
        let result = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(bytes)?;
            file.sync_all()?;
            fs::rename(temp, self.dir.join(name))?;
            self.directory.sync_all()
        })();
        result.map_err(|_| Failure("cannot durably replace gateway state"))
    }
}

fn create_or_open_lock(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path);
    match file {
        Ok(file) => {
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(|_| Failure("cannot set private lock mode"))?;
            Ok(file)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            open_private(path)?.ok_or(Failure("gateway lock disappeared"))
        }
        Err(_) => Err(Failure("cannot create gateway lock")),
    }
}

fn check_mode(file: &File, mode: u32) -> Result<fs::Metadata> {
    let metadata = file
        .metadata()
        .map_err(|_| Failure("cannot verify private permissions"))?;
    if metadata.permissions().mode() & 0o7777 != mode {
        return Err(Failure("incorrect private file or directory mode"));
    }
    Ok(metadata)
}

pub(crate) fn open_private(path: &Path) -> Result<Option<File>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    match file {
        Ok(file) if check_mode(&file, 0o600)?.is_file() => Ok(Some(file)),
        Ok(_) => Err(Failure("expected a private regular file")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Failure("cannot open private file")),
    }
}

pub(crate) fn read_bounded(source: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    source
        .take(limit + 1)
        .read_to_end(&mut buffer)
        .map_err(|_| Failure("cannot read bounded input"))?;
    if buffer.len() as u64 > limit {
        return Err(Failure("bounded input exceeds byte limit"));
    }
    Ok(buffer)
}
