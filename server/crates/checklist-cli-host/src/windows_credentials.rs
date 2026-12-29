//! Windows DPAPI-encrypted private credential store with user-only protected NTFS DACLs.

use checklist_client::transport::win32::{
    dacl::{create_private_dir, read_private_file, write_private_file},
    dpapi::{protect_bytes, unprotect_bytes},
};
use std::{
    env,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

const MAGIC: &[u8] = b"cl-dpapi-v1\n";

/// Private per-user credential directory protected by Windows user-only DACLs and DPAPI.
pub struct WindowsCredentialStore {
    dir: PathBuf,
}

impl WindowsCredentialStore {
    /// Default Windows per-user credential store (`%LOCALAPPDATA%\Checklist\credentials`).
    pub fn default_dir() -> io::Result<PathBuf> {
        let base = env::var_os("LOCALAPPDATA")
            .or_else(|| env::var_os("USERPROFILE"))
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "LOCALAPPDATA is not set"))?;
        Ok(PathBuf::from(base).join("Checklist").join("credentials"))
    }

    /// Create or verify the private credential directory with a user-only protected DACL.
    pub fn open(dir: PathBuf) -> io::Result<Self> {
        let _handle = create_private_dir(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Encrypt `plaintext` with DPAPI (bound to current user and `purpose`) and write atomically
    /// with a user-only protected NTFS DACL.
    pub fn save(&self, name: &str, purpose: &str, plaintext: &[u8]) -> io::Result<()> {
        validate_name(name)?;
        let _handle = create_private_dir(&self.dir)?;
        let protected = protect_bytes(plaintext, Some(purpose.as_bytes()))?;
        let mut payload = Vec::with_capacity(MAGIC.len() + protected.len());
        payload.extend_from_slice(MAGIC);
        payload.extend_from_slice(&protected);
        write_private_file(&self.dir, name, &payload)
    }

    /// Read a private credential file (verifying non-reparse, single-link, user-only DACL) and
    /// decrypt with DPAPI using `purpose`.
    pub fn load(&self, name: &str, purpose: &str, max_bytes: u64) -> io::Result<Vec<u8>> {
        validate_name(name)?;
        let raw = read_private_file(&self.dir.join(name), max_bytes)?;
        let ciphertext = raw
            .strip_prefix(MAGIC)
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "invalid credential format"))?;
        unprotect_bytes(ciphertext, Some(purpose.as_bytes()))
    }
}

fn validate_name(name: &str) -> io::Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 128
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    valid
        .then_some(())
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "invalid credential file name"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn windows_credential_store_encrypts_with_dpapi_and_enforces_user_only_dacl() {
        let dir = env::temp_dir().join(format!("cl-win-cred-{}", Uuid::new_v4()));
        let store = WindowsCredentialStore::open(dir.clone()).unwrap();
        let secret = br#"{"refresh_token":"super-secret-token"}"#;
        store.save("machine.cred", "checklist-machine-v1", secret).unwrap();

        // On-disk bytes must be DPAPI-encrypted (not plaintext).
        let on_disk = fs::read(store.dir().join("machine.cred")).unwrap();
        assert!(on_disk.starts_with(MAGIC));
        assert!(!on_disk.windows(secret.len()).any(|w| w == secret));

        // Round-trip succeeds with matching purpose, fails with wrong purpose.
        assert_eq!(
            store
                .load("machine.cred", "checklist-machine-v1", 64 * 1024)
                .unwrap(),
            secret
        );
        assert!(
            store
                .load("machine.cred", "wrong-purpose", 64 * 1024)
                .is_err()
        );
        assert!(store.save("../escape", "checklist-machine-v1", secret).is_err());

        // Weakening ACLs causes load to refuse.
        let status = std::process::Command::new("icacls")
            .arg(store.dir().join("machine.cred"))
            .args(["/grant", "*S-1-5-32-545:(R)"])
            .status()
            .unwrap();
        assert!(status.success());
        assert!(
            store
                .load("machine.cred", "checklist-machine-v1", 64 * 1024)
                .is_err()
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
