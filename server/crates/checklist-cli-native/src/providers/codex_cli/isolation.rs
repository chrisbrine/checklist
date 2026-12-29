use super::proof_refused;
use checklist_cli_native_proof::procfs::{Process as ProcProcess, status_field};
use checklist_client::transport::encode_hex;
use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    os::{
        linux::net::SocketAddrExt,
        unix::{
            fs::MetadataExt,
            net::{SocketAddr, UnixListener},
        },
    },
    path::{Component, Path, PathBuf},
};

const CGROUP_ROOT: &str = "/sys/fs/cgroup";
const PROC_ROOT: &str = "/proc";

#[derive(Clone, Copy, Eq, PartialEq)]
struct Inode(u64, u64);

impl Inode {
    fn of(metadata: &Metadata) -> Self {
        Self(metadata.dev(), metadata.ino())
    }
}

#[derive(Eq, PartialEq)]
struct Process {
    parent: i32,
    start_time: u64,
    exe: Inode,
}

pub(super) struct Isolation {
    uid: u32,
    provider_pid: i32,
    provider: Process,
    peer_pid: i32,
    peer: Process,
    cgroup: String,
    cwd: PathBuf,
    root: Inode,
    _uid_lease: UnixListener,
}

impl Isolation {
    pub(super) fn check(
        supervisor: i32,
        provider_pid: i32,
        peer_pid: i32,
        uid: u32,
        executable_sha256: &str,
        cwd: PathBuf,
    ) -> io::Result<Self> {
        if uid == 0 || provider_pid <= 1 || peer_pid <= 1 || provider_pid == peer_pid {
            return Err(proof_refused());
        }
        let provider = process(provider_pid, uid)?;
        let peer = process(peer_pid, uid)?;
        let shim = fs::metadata("/proc/self/exe")?;
        trusted_path(&fs::read_link("/proc/self/exe")?)?;
        if provider.parent != supervisor
            || peer.parent != provider_pid
            || peer.start_time < provider.start_time
            || peer.exe != Inode::of(&shim)
        {
            return Err(proof_refused());
        }
        let cgroup = process_cgroup(provider_pid)?;
        if cgroup == process_cgroup(supervisor)?
            || cgroup == process_cgroup(std::process::id().cast_signed())?
        {
            return Err(proof_refused());
        }
        verify_cgroup(&cgroup)?;
        let uid_addr = SocketAddr::from_abstract_name(format!("checklist.provider-uid.{uid}"))?;
        let uid_lease = UnixListener::bind_addr(&uid_addr)?;
        let root = workspace(&cwd, provider_pid)?;
        verify_executable(provider_pid, &provider, executable_sha256)?;
        let isolation = Self {
            uid,
            provider_pid,
            provider,
            peer_pid,
            peer,
            cgroup,
            cwd,
            root,
            _uid_lease: uid_lease,
        };
        isolation.verify()?;
        Ok(isolation)
    }

    pub(super) fn workspace_fingerprint(&self, root_ref: &str) -> io::Result<String> {
        let data = serde_jcs::to_vec(&(
            "checklist-cli-workspace-v1",
            root_ref,
            self.root.0.to_string(),
            self.root.1.to_string(),
        ))
        .map_err(io::Error::other)?;
        Ok(encode_hex(
            ring::digest::digest(&ring::digest::SHA256, &data).as_ref(),
        ))
    }

    pub(super) fn verify(&self) -> io::Result<()> {
        if process(self.provider_pid, self.uid)? != self.provider
            || process(self.peer_pid, self.uid)? != self.peer
            || process_cgroup(self.provider_pid)? != self.cgroup
            || process_cgroup(self.peer_pid)? != self.cgroup
            || workspace(&self.cwd, self.provider_pid)? != self.root
            || workspace(&self.cwd, self.peer_pid)? != self.root
        {
            return Err(proof_refused());
        }
        // Recheck both endpoints after reading their cgroup and workspace.
        if process(self.provider_pid, self.uid)? != self.provider
            || process(self.peer_pid, self.uid)? != self.peer
        {
            return Err(proof_refused());
        }
        Ok(())
    }
}

fn proc_entry(pid: i32) -> ProcProcess {
    ProcProcess::new(Path::new(PROC_ROOT), pid)
}

fn workspace(expected: &Path, pid: i32) -> io::Result<Inode> {
    let entry = proc_entry(pid);
    if !expected.is_absolute()
        || fs::canonicalize(expected)? != expected
        || Path::new(&entry.cwd().map_err(|_| proof_refused())?) != expected
    {
        return Err(proof_refused());
    }
    let (dev, ino) = entry.cwd_identity().map_err(|_| proof_refused())?;
    let actual = Inode(dev, ino);
    if actual != Inode::of(&fs::metadata(expected)?) {
        return Err(proof_refused());
    }
    Ok(actual)
}

fn process(pid: i32, uid: u32) -> io::Result<Process> {
    let entry = proc_entry(pid);
    let stat = entry.runnable_stat().map_err(|_| proof_refused())?;
    let text = entry.status_text().map_err(|_| proof_refused())?;
    let field = |key| status_field(&text, key).ok_or_else(proof_refused);
    let expected = uid.to_string();
    let uids: Vec<_> = field("Uid:")?.split_whitespace().collect();
    if uids != [expected.as_str(); 4] || field("NoNewPrivs:")? != "1" || field("TracerPid:")? != "0"
    {
        return Err(proof_refused());
    }
    for key in ["CapPrm:", "CapEff:", "CapAmb:"] {
        if field(key)? != "0000000000000000" {
            return Err(proof_refused());
        }
    }
    if field("Gid:")?
        .split_whitespace()
        .chain(field("Groups:")?.split_whitespace())
        .any(|group| group == "0")
    {
        return Err(proof_refused());
    }
    let (dev, ino) = entry.exe_identity().map_err(|_| proof_refused())?;
    if entry.runnable_stat().map_err(|_| proof_refused())? != stat {
        return Err(proof_refused());
    }
    Ok(Process {
        parent: stat.ppid,
        start_time: stat.start,
        exe: Inode(dev, ino),
    })
}

fn process_cgroup(pid: i32) -> io::Result<String> {
    proc_entry(pid).cgroup().map_err(|_| proof_refused())
}

fn verify_cgroup(cgroup: &str) -> io::Result<()> {
    let relative = cgroup.strip_prefix('/').ok_or_else(proof_refused)?;
    if relative.is_empty()
        || !Path::new(relative)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(proof_refused());
    }
    let path = Path::new(CGROUP_ROOT).join(relative);
    trusted_path(&path)?;
    for dir in path
        .ancestors()
        .take_while(|dir| dir.starts_with(CGROUP_ROOT))
    {
        for file in ["cgroup.procs", "cgroup.threads"] {
            trusted_node(&fs::symlink_metadata(dir.join(file))?)?;
        }
    }
    if fs::read_to_string(path.join("cgroup.type"))?.trim() != "domain" {
        return Err(proof_refused());
    }
    Ok(())
}

pub(super) fn trusted_path(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || fs::canonicalize(path)? != path {
        return Err(proof_refused());
    }
    for item in path.ancestors() {
        trusted_node(&fs::symlink_metadata(item)?)?;
    }
    Ok(())
}

fn trusted_node(metadata: &Metadata) -> io::Result<()> {
    if metadata.uid() != 0 || metadata.mode() & 0o022 != 0 || metadata.file_type().is_symlink() {
        return Err(proof_refused());
    }
    Ok(())
}

fn verify_executable(pid: i32, process: &Process, expected: &str) -> io::Result<()> {
    let executable = PathBuf::from(format!("/proc/{pid}/exe"));
    let path = fs::read_link(&executable)?;
    trusted_path(&path)?;
    let mut image = File::open(executable)?;
    let metadata = image.metadata()?;
    if !metadata.file_type().is_file()
        || Inode::of(&metadata) != process.exe
        || Inode::of(&fs::metadata(path)?) != process.exe
    {
        return Err(proof_refused());
    }
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = image.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    if expected != encode_hex(digest.finish().as_ref()) {
        return Err(proof_refused());
    }
    Ok(())
}
