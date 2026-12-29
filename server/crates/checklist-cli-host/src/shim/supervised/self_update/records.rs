//! The root-only records of the updater: the CLI it installed and the CLI that
//! failed to start. Each record is written through a staged file and a rename.

use super::{FAILED, PREVIOUS, RECORD, Updater, digest_file};
use checklist_client::transport::encode_hex;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    time::UNIX_EPOCH,
};

/// Seconds from the Unix epoch to the Core Foundation epoch (1 January 2001).
const APPLE_EPOCH: f64 = 978_307_200.0;

impl Updater {
    /// Record the installed CLI and the previous binary.
    pub(super) fn record(&self, installed: &[u8; 32], signed_at: Option<f64>) -> io::Result<()> {
        let previous = digest_file(&self.path(PREVIOUS))?;
        self.write_record(
            RECORD,
            &serde_json::json!({
                "sha256": encode_hex(installed),
                "signed_at": signed_at,
                "previous_sha256": encode_hex(&previous),
            }),
        )
    }

    /// Record the binary at the protected path as installed by this updater.
    pub(super) fn note_installed(&self) -> io::Result<()> {
        let target = self.target();
        self.record(&digest_file(&target)?, (self.seams.verify)(&target))
    }

    /// Record the binary at the protected path as one that failed to start.
    pub(super) fn note_failure(&self) -> io::Result<()> {
        let target = self.target();
        let signed_at = (self.seams.verify)(&target)
            .ok_or_else(|| io::Error::other("the failed CLI has no signed time"))?;
        self.write_record(
            FAILED,
            &serde_json::json!({
                "sha256": encode_hex(&digest_file(&target)?),
                "signed_at": signed_at,
            }),
        )
    }

    /// A CLI that failed to start is not tried again; a build signed after it can be.
    pub(super) fn after_failure(&self, candidate: f64) -> Result<(), &'static str> {
        match self.read_record(FAILED)["signed_at"].as_f64() {
            Some(failed) if candidate <= failed => {
                Err("a CLI signed at or after this copy failed to start; a later build is needed")
            }
            _ => Ok(()),
        }
    }

    /// The installer pins the CLI it placed: an owner rollback stays until a build
    /// signed after that installation. The updater's own installs carry a record.
    pub(super) fn installer_pin(
        &self,
        candidate: f64,
        installed: &[u8; 32],
    ) -> Result<(), &'static str> {
        if self.read_record(RECORD)["sha256"].as_str() == Some(encode_hex(installed).as_str()) {
            return Ok(());
        }
        let placed = fs::symlink_metadata(self.target())
            .and_then(|metadata| metadata.created())
            .map_err(|_| "the installed CLI has no creation time")?;
        let placed = placed
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64())
            - APPLE_EPOCH;
        if candidate > placed {
            Ok(())
        } else {
            Err("the installer placed the installed CLI after the copy was signed")
        }
    }

    /// Read a record. A missing or unreadable record is empty: the installer pin then
    /// applies, and no earlier start failure is known.
    fn read_record(&self, name: &str) -> serde_json::Value {
        fs::read(self.path(name))
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }

    fn write_record(&self, name: &str, record: &serde_json::Value) -> io::Result<()> {
        let staged = format!("{name}.staged");
        self.remove(&staged)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.path(&staged))?;
        file.write_all(record.to_string().as_bytes())?;
        file.sync_all()?;
        fs::rename(self.path(&staged), self.path(name))?;
        File::open(&self.directory)?.sync_all()
    }
}
