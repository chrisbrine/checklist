//! The root supervisor replaces its protected CLI from the signed app's nested CLI.
//!
//! The app path is user-writable, so it grants no trust. The supervisor copies the
//! source into a root-only staging file and verifies only that copy: the Developer ID
//! requirement on every slice, Hardened Runtime, both universal slices, a signed time
//! newer than the installed CLI's, and one start of the copy. A rename swaps the copy
//! in and keeps the previous binary for rollback.

mod process;
mod records;

use super::{CLI_PATH, log_event, protected_path, signature};
use ring::digest::{Context, SHA256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

/// The nested CLI of the installed, signed app.
const APP_CLI_PATH: &str = "/Applications/Checklist.app/Contents/MacOS/checklist";
/// The serving supervisor checks the source identity at most once in this period.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(300);
const SIZE_LIMIT: u64 = 128 * 1024 * 1024;
const STAGED: &str = "checklist.staged";
const PREVIOUS: &str = "checklist.previous";
const PREVIOUS_LINK: &str = "checklist.previous.link";
const RECORD: &str = "cli-installed.json";
const FAILED: &str = "cli-failed.json";
/// Live workloads defer a new source for at most this many checks (30 minutes).
const DEFERRAL_LIMIT: u32 = 6;
const ARM64: u32 = 0x0100_000c;
const X86_64: u32 = 0x0100_0007;

/// The operations that touch code signatures and processes. Production uses the
/// functions of `Updater::installed`; tests supply their own.
struct Seams {
    /// Return the signed time of a file that meets the CLI requirement, else `None`.
    verify: fn(&Path) -> Option<f64>,
    /// Start the verified copy once and require a clean exit.
    start: fn(&Path) -> io::Result<()>,
    /// Replace this process image with the installed CLI; return only on failure.
    exec: fn(&Path) -> io::Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SourceId {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
}

impl SourceId {
    fn at(path: &Path) -> io::Result<Self> {
        Ok(Self::of(&fs::symlink_metadata(path)?))
    }

    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// The source is unchanged, or it is the installed binary.
    Current,
    /// Workloads are live; nothing was read or written. A later check retries.
    Deferred,
    /// The copy failed a rule; the installed binary is unchanged.
    Refused(String),
    /// The verified copy is now the protected CLI. Call `restart`.
    Installed,
}

pub struct Updater {
    source: PathBuf,
    directory: PathBuf,
    owner: u32,
    seams: Seams,
    seen: Option<SourceId>,
    /// The source that live workloads deferred, and the number of deferred checks.
    deferred: Option<(SourceId, u32)>,
}

impl Updater {
    /// The production layout: the app CLI, the root-owned machine directory, the
    /// Developer ID check of `signature::signed_cli` and a real start and exec.
    pub fn installed() -> Self {
        let target = Path::new(CLI_PATH);
        let seams = Seams {
            verify: signature::signed_cli,
            start: process::start_check,
            exec: process::exec_in_place,
        };
        Self::new(
            APP_CLI_PATH.into(),
            target.parent().unwrap_or(target).into(),
            0,
            seams,
        )
    }

    fn new(source: PathBuf, directory: PathBuf, owner: u32, seams: Seams) -> Self {
        Self {
            source,
            directory,
            owner,
            seams,
            seen: None,
            deferred: None,
        }
    }

    /// Check the source once and log the result. `idle` is false while workloads are
    /// live; the check then changes nothing for up to `DEFERRAL_LIMIT` checks of one
    /// new source, and then runs anyway (the shims reconnect after the exec).
    pub fn check(&mut self, idle: bool) -> Outcome {
        if !idle && !self.deferral_over() {
            return Outcome::Deferred;
        }
        let outcome = match self.evaluate() {
            Ok(outcome) => outcome,
            Err(error) => Outcome::Refused(format!("{error}")),
        };
        if let Outcome::Refused(reason) = &outcome {
            log_event("cli update refused", reason);
            let _ = self.remove(STAGED);
        }
        outcome
    }

    /// Count one deferred check of a new source; return true once the limit is passed.
    fn deferral_over(&mut self) -> bool {
        let Ok(current) = SourceId::at(&self.source) else {
            return false;
        };
        if self.seen == Some(current) {
            return false;
        }
        let count = match self.deferred {
            Some((source, count)) if source == current => count + 1,
            _ => {
                log_event(
                    "cli update deferred",
                    &"workloads are live; the next check tries again",
                );
                1
            }
        };
        self.deferred = Some((current, count));
        let over = count > DEFERRAL_LIMIT;
        if over {
            log_event(
                "cli update forced after deferral",
                &"workloads are still live after 30 minutes",
            );
        }
        over
    }

    /// Execute the installed CLI in place: the process keeps its launchd job and ID.
    /// If the exec returns, record the failed CLI and put the previous binary back so
    /// that the file at the protected path matches the running image again.
    pub fn restart(&self) {
        let error = (self.seams.exec)(&self.target());
        log_event("cli update restart failed", &error);
        if let Err(error) = self.note_failure() {
            log_event("cli update failure record failed", &error);
        }
        if let Err(error) = self.restore() {
            log_event("cli update rollback failed", &error);
            return;
        }
        log_event("cli update rolled back", &"the previous CLI is installed");
        if let Err(error) = self.note_installed() {
            log_event("cli update record failed", &error);
        }
    }

    fn restore(&self) -> io::Result<()> {
        self.remove(PREVIOUS_LINK)?;
        fs::hard_link(self.path(PREVIOUS), self.path(PREVIOUS_LINK))?;
        fs::rename(self.path(PREVIOUS_LINK), self.target())?;
        File::open(&self.directory)?.sync_all()
    }

    fn evaluate(&mut self) -> io::Result<Outcome> {
        self.protected_directory()?;
        let source = open_source(&self.source)?;
        let first = SourceId::of(&source.metadata()?);
        if self.seen == Some(first) {
            return Ok(Outcome::Current);
        }
        self.seen = Some(first);
        self.deferred = None;
        log_event(
            "cli update",
            &"the app CLI changed; verifying a protected copy",
        );
        let candidate = self.stage(source, first)?;
        let installed = digest_file(&self.target())?;
        if candidate == installed {
            self.remove(STAGED)?;
            return Ok(Outcome::Current);
        }
        let signed = match self.verified() {
            Ok(signed) => signed,
            Err(reason) => return Ok(Outcome::Refused(reason.into())),
        };
        // Both files passed the signature check, so their hashes reveal no root-only file.
        let shas = format!(
            "candidate {} installed {}",
            hex(&candidate),
            hex(&installed)
        );
        if let Err(reason) = self.admit(signed, &installed) {
            return Ok(Outcome::Refused(format!("{reason}; {shas}")));
        }
        self.swap()?;
        // The new binary is in place: a failed record must not stop the restart.
        if let Err(error) = self.record(&candidate, Some(signed.0)) {
            log_event("cli update record failed", &error);
        }
        log_event("cli update installed", &shas);
        Ok(Outcome::Installed)
    }

    fn protected_directory(&self) -> io::Result<()> {
        if self.owner == 0 {
            return protected_path(&self.directory, true);
        }
        let metadata = fs::symlink_metadata(&self.directory)?;
        if !metadata.is_dir() || metadata.uid() != self.owner || metadata.mode() & 0o022 != 0 {
            return Err(io::Error::other("the machine directory is not protected"));
        }
        Ok(())
    }

    /// Copy the open source into a new root-only staging file and hash the copy.
    fn stage(&self, mut source: File, first: SourceId) -> io::Result<[u8; 32]> {
        self.remove(STAGED)?;
        let mut staged = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.path(STAGED))?;
        let mut copy = Hashed::new(&mut staged);
        let total = io::copy(&mut (&mut source).take(SIZE_LIMIT + 1), &mut copy)?;
        if total > SIZE_LIMIT {
            return Err(io::Error::other("the app CLI is above the size limit"));
        }
        let digest = copy.finish()?;
        unchanged(first, SourceId::of(&source.metadata()?), total)?;
        staged.sync_all()?;
        Ok(digest)
    }

    /// Return the signed times of the staged copy and of the installed binary, which
    /// must both meet the CLI requirement.
    fn verified(&self) -> Result<(f64, f64), &'static str> {
        let staged = self.path(STAGED);
        if !universal(&staged).map_err(|_| "the copy is unreadable")? {
            return Err("the copy is not a universal arm64 and x86_64 binary");
        }
        let candidate = (self.seams.verify)(&staged).ok_or(
            "the copy does not meet the Developer ID requirement for org.checklist.app.cli",
        )?;
        let installed = (self.seams.verify)(&self.target())
            .ok_or("the installed CLI does not meet the requirement; use the installer")?;
        Ok((candidate, installed))
    }

    /// Apply the version rules, then start the verified copy once.
    fn admit(&self, (candidate, installed): (f64, f64), digest: &[u8; 32]) -> Result<(), String> {
        newer(candidate, installed)?;
        self.after_failure(candidate)?;
        self.installer_pin(candidate, digest)?;
        (self.seams.start)(&self.path(STAGED))
            .map_err(|error| format!("the copy failed its start check: {error}"))
    }

    /// Keep the installed binary as the rollback copy, then rename the copy over it.
    fn swap(&self) -> io::Result<()> {
        let staged = self.path(STAGED);
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
        self.remove(PREVIOUS_LINK)?;
        fs::hard_link(self.target(), self.path(PREVIOUS_LINK))?;
        fs::rename(self.path(PREVIOUS_LINK), self.path(PREVIOUS))?;
        fs::rename(&staged, self.target())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    fn target(&self) -> PathBuf {
        self.path("checklist")
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        match fs::remove_file(self.path(name)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// Open the app CLI without following a final symbolic link or blocking on a
/// special file, and accept only a regular file within the size limit. A hard link
/// or a root-owned file can be a root-only file under the app path, so it is refused.
fn open_source(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| match error.raw_os_error() {
            Some(libc::ELOOP) => io::Error::other("the app CLI is a symbolic link"),
            _ => error,
        })?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > SIZE_LIMIT {
        return Err(io::Error::other(
            "the app CLI is not a regular file within the size limit",
        ));
    }
    if metadata.nlink() != 1 || metadata.uid() == 0 {
        return Err(io::Error::other(
            "the app CLI has another hard link or a root owner",
        ));
    }
    Ok(file)
}

fn unchanged(first: SourceId, last: SourceId, copied: u64) -> io::Result<()> {
    if first != last || copied != last.size {
        return Err(io::Error::other("the app CLI changed during the copy"));
    }
    Ok(())
}

/// A candidate must carry a strictly later signed time than the installed CLI.
fn newer(candidate: f64, installed: f64) -> Result<(), &'static str> {
    if candidate.is_finite() && installed.is_finite() && candidate > installed {
        Ok(())
    } else {
        Err("the copy is not newer than the installed CLI")
    }
}

/// Require a Mach-O universal header that lists both arm64 and x86_64 slices.
fn universal(path: &Path) -> io::Result<bool> {
    fn word(bytes: &[u8], index: usize) -> u32 {
        u32::from_be_bytes([
            bytes[index],
            bytes[index + 1],
            bytes[index + 2],
            bytes[index + 3],
        ])
    }
    let mut header = [0_u8; 8 + 20 * 20];
    let mut file = File::open(path)?;
    file.read_exact(&mut header[..8])?;
    let count = word(&header, 4) as usize;
    if word(&header, 0) != 0xcafe_babe || !(1..=20).contains(&count) {
        return Ok(false);
    }
    file.read_exact(&mut header[8..8 + count * 20])?;
    let types: Vec<u32> = (0..count)
        .map(|slice| word(&header, 8 + slice * 20))
        .collect();
    Ok(types.contains(&ARM64) && types.contains(&X86_64))
}

fn digest_file(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let mut sink = io::sink();
    let mut hashed = Hashed::new(&mut sink);
    io::copy(&mut file, &mut hashed)?;
    hashed.finish()
}

/// A writer that passes bytes on and hashes exactly the bytes it wrote.
struct Hashed<'a, W: Write> {
    inner: &'a mut W,
    context: Context,
}

impl<'a, W: Write> Hashed<'a, W> {
    fn new(inner: &'a mut W) -> Self {
        Self {
            inner,
            context: Context::new(&SHA256),
        }
    }

    fn finish(self) -> io::Result<[u8; 32]> {
        self.context
            .finish()
            .as_ref()
            .try_into()
            .map_err(io::Error::other)
    }
}

impl<W: Write> Write for Hashed<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.inner.write(bytes)?;
        self.context.update(&bytes[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests;
