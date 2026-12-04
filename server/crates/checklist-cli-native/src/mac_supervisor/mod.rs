mod launch;
mod lifecycle;
mod provider;
mod provision;

use checklist_cli_host::shim::supervised::{
    CLI_PATH, SOCKET_PATH, private_descriptors, signed_process,
};
use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{net::UnixListener, task::JoinSet, time::timeout};

#[derive(Clone, Copy)]
pub enum Mode {
    Listen,
    Initialize,
    Pair,
}

pub async fn run(origin: &str, mode: Mode) -> io::Result<()> {
    // SAFETY: these calls operate on the current process.
    require_root(unsafe { libc::geteuid() }, unsafe { libc::getegid() })?;
    signed_process(std::process::id() as i32, Path::new(CLI_PATH))?;
    private_descriptors()?;
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the limit is initialized and remains live throughout the call.
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let store = provision::Store::open(origin, matches!(mode, Mode::Initialize))?;
    match mode {
        Mode::Listen => listen(store).await,
        Mode::Initialize => {
            println!("{}", store.fingerprint()?);
            Ok(())
        }
        Mode::Pair => timeout(Duration::from_secs(30), store.pair()).await?,
    }
}

#[doc(hidden)]
pub fn stage_workspace() -> io::Result<()> {
    crate::machine_host::stage_workspace()
}

fn require_root(uid: u32, gid: u32) -> io::Result<()> {
    if (uid, gid) == (0, 0) {
        Ok(())
    } else {
        Err(io::Error::other("Mac supervisor requires root UID and GID"))
    }
}

async fn listen(store: provision::Store) -> io::Result<()> {
    let _path = SocketPath::prepare(Path::new(SOCKET_PATH))?;
    let listener = UnixListener::bind(SOCKET_PATH)?;
    fs::set_permissions(SOCKET_PATH, fs::Permissions::from_mode(0o666))?;
    let store = Arc::new(store);
    let mut workers = JoinSet::new();
    loop {
        if workers.len() == 16 {
            let _ = workers.join_next().await;
        }
        let (stream, _) = listener.accept().await?;
        let store = Arc::clone(&store);
        // The production supervisor always uses the refusing provider.
        workers.spawn(async move {
            let _ = launch::serve(stream, &store, &launch::Kernel, &provider::Refuse).await;
        });
    }
}

struct SocketPath<'a>(&'a Path);

impl<'a> SocketPath<'a> {
    fn prepare(path: &'a Path) -> io::Result<Self> {
        // The protected provisioning lease excludes earlier supervisors.
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_socket() && metadata.uid() == 0 => {
                fs::remove_file(path)?;
            }
            Ok(_) => return Err(io::Error::other("unexpected Mac supervisor socket path")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(Self(path))
    }
}

impl Drop for SocketPath<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mac_supervisor_root_check_uses_both_ids() {
        assert!(super::require_root(0, 0).is_ok());
        for (uid, gid) in [(501, 0), (0, 20), (501, 20)] {
            assert!(super::require_root(uid, gid).is_err());
        }
    }
}
