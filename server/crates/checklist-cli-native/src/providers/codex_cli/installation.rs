use super::{isolation::trusted_path, proof_refused};
use serde::Deserialize;
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read},
    os::unix::{ffi::OsStrExt, fs::FileTypeExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

const PROC_LIMIT: u64 = 64 * 1024;
const RECORD_LIMIT: u64 = 8 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallationRecord {
    native_installation: String,
    provider: String,
    profile: PathBuf,
    executable_sha256: String,
}

pub(super) fn verify(
    pid: i32,
    provider: &str,
    observed_profile: Option<&Path>,
    executable_sha256: &str,
    native_installation: &str,
) -> io::Result<()> {
    // The pinned providers get native commands through supervisor-created pipes.
    for fd in [0, 1] {
        let pipe = fs::metadata(format!("/proc/{pid}/fd/{fd}"))?;
        if !pipe.file_type().is_fifo() || pipe.uid() != 0 || pipe.mode() & 0o077 != 0 {
            return Err(proof_refused());
        }
    }
    let profile_key = match provider {
        "claude" => b"CLAUDE_CONFIG_DIR=".as_slice(),
        "codex" => {
            let command = read_limited(File::open(format!("/proc/{pid}/cmdline"))?, PROC_LIMIT)?;
            let args = command.split(|byte| *byte == 0).skip(1);
            if !args.eq([b"app-server".as_slice(), b"--listen", b"stdio://", b""]) {
                return Err(proof_refused());
            }
            b"CODEX_HOME=".as_slice()
        }
        _ => return Err(proof_refused()),
    };
    let profile = launch_profile(pid, profile_key)?;
    if !profile.is_absolute()
        || fs::canonicalize(&profile)? != profile
        || !profile.is_dir()
        || observed_profile.is_some_and(|observed| observed != profile)
    {
        return Err(proof_refused());
    }
    let record = profile
        .parent()
        .ok_or_else(proof_refused)?
        .join("installation.json");
    trusted_path(&record)?;
    let record = File::open(record)?;
    if !record.metadata()?.is_file() {
        return Err(proof_refused());
    }
    let record: InstallationRecord = serde_json::from_slice(&read_limited(record, RECORD_LIMIT)?)
        .map_err(|_| proof_refused())?;
    if record.provider != provider
        || record.profile != profile
        || record.executable_sha256 != executable_sha256
        || record.native_installation != native_installation
    {
        return Err(proof_refused());
    }
    Ok(())
}

fn launch_profile(pid: i32, key: &[u8]) -> io::Result<PathBuf> {
    let mut environment = read_limited(File::open(format!("/proc/{pid}/environ"))?, PROC_LIMIT)?;
    let mut profiles = environment
        .split(|byte| *byte == 0)
        .filter_map(|entry| entry.strip_prefix(key));
    let profile = profiles
        .next()
        .map(|path| PathBuf::from(OsStr::from_bytes(path)));
    let unique = profiles.next().is_none();
    environment.fill(0);
    profile.filter(|_| unique).ok_or_else(proof_refused)
}

fn read_limited(file: File, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bytes.fill(0);
        return Err(proof_refused());
    }
    Ok(bytes)
}
