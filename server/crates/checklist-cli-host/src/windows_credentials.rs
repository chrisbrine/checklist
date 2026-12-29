//! Windows DPAPI-encrypted private credential store with user-only protected NTFS DACLs.

use checklist_client::transport::win32::{
    dacl::{pin_private_dir, read_private_file, verify_user_only_dacl, write_private_file},
    dpapi::{protect_bytes, unprotect_bytes},
    fs::open_canonical_root,
};
use std::{
    env,
    fs::File,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

const MAGIC: &[u8] = b"cl-dpapi-v1\n";
const STORE_PATH: &str = r"Checklist\credentials";

/// Private per-user credential directory protected by Windows user-only DACLs and DPAPI.
pub struct WindowsCredentialStore {
    dir: PathBuf,
    app: Option<File>,
    credentials: File,
}

fn default_dir() -> io::Result<PathBuf> {
    let base = env::var_os("LOCALAPPDATA")
        .or_else(|| env::var_os("USERPROFILE"))
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "Windows profile is not set"))?;
    Ok(PathBuf::from(base).join(STORE_PATH))
}

impl WindowsCredentialStore {
    /// Create or verify the private credential directory with a user-only protected DACL.
    /// Pass `None` for the current profile's default store.
    pub fn open(dir: impl Into<Option<PathBuf>>) -> io::Result<Self> {
        let dir = dir.into().map_or_else(default_dir, Ok)?;
        // Only the default layout owns its parent. Never rewrite a custom path's parent ACL.
        let app = if dir.ends_with(STORE_PATH) {
            let parent = dir.parent().ok_or(ErrorKind::InvalidInput)?;
            let base = parent.parent().ok_or(ErrorKind::InvalidInput)?;
            let _profile = open_canonical_root(base)?;
            Some(pin_private_dir(parent)?)
        } else {
            None
        };
        let credentials = pin_private_dir(&dir)?;
        Ok(Self { dir, app, credentials })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn verify_directories(&self) -> io::Result<()> {
        if let Some(app) = &self.app {
            verify_user_only_dacl(app)?;
        }
        verify_user_only_dacl(&self.credentials)
    }

    /// Encrypt `plaintext` with DPAPI (bound to current user and `purpose`) and write atomically
    /// with a user-only protected NTFS DACL.
    pub fn save(&self, name: &str, purpose: &str, plaintext: &[u8]) -> io::Result<()> {
        validate_name(name)?;
        self.verify_directories()?;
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
        self.verify_directories()?;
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
    use checklist_client::transport::win32::fs::open_nofollow;
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn fresh_profile_creates_both_private_directories_and_reloads() {
        // Isolate LOCALAPPDATA from other tests running in this process.
        if let Some(profile) = env::var_os("CHECKLIST_TEST_FRESH_PROFILE") {
            assert_eq!(env::var_os("LOCALAPPDATA").as_ref(), Some(&profile));
            check_fresh_profile(Path::new(&profile));
            return;
        }
        let profile = env::temp_dir().join(format!("cl-profile-{}", Uuid::new_v4()));
        fs::create_dir(&profile).unwrap();
        let status = std::process::Command::new(env::current_exe().unwrap())
            .arg("fresh_profile_creates_both_private_directories_and_reloads")
            .env("CHECKLIST_TEST_FRESH_PROFILE", &profile)
            .env("LOCALAPPDATA", &profile)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(profile.join(STORE_PATH).join("machine.cred").is_file());
        fs::remove_dir_all(profile).unwrap();
    }

    fn check_fresh_profile(profile: &Path) {
        let dir = profile.join("Checklist").join("credentials");
        assert!(!profile.join("Checklist").exists());
        let store = WindowsCredentialStore::open(None).unwrap();
        assert_eq!(store.dir(), dir);
        for path in [profile.join("Checklist"), dir.clone()] {
            verify_user_only_dacl(&open_nofollow(&path, false).unwrap()).unwrap();
        }
        store.save("machine.cred", "machine", b"test").unwrap();
        drop(store);
        let reopened = WindowsCredentialStore::open(None).unwrap();
        assert_eq!(
            reopened.load("machine.cred", "machine", 4096).unwrap(),
            b"test"
        );
        grant_users_read(&profile.join("Checklist"));
        assert!(reopened.save("machine.cred", "machine", b"new").is_err());
        assert!(reopened.load("machine.cred", "machine", 4096).is_err());
    }

    #[test]
    fn default_store_refuses_junctions_at_either_component() {
        let profile = env::temp_dir().join(format!("cl-junction-{}", Uuid::new_v4()));
        let outside = profile.join("outside");
        assert!(WindowsCredentialStore::open(profile.join(STORE_PATH)).is_err());
        assert!(!profile.exists());
        fs::create_dir_all(&outside).unwrap();
        let dir = profile.join(STORE_PATH);
        for link in [profile.join("Checklist"), dir.clone()] {
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&outside)
                .status()
                .unwrap();
            assert!(status.success());
            assert!(WindowsCredentialStore::open(dir.clone()).is_err());
            assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
            fs::remove_dir(link).unwrap();
        }
        fs::remove_dir_all(profile).unwrap();
    }

    fn grant_users_read(path: &Path) {
        let status = std::process::Command::new("icacls")
            .arg(path)
            .args(["/grant", "*S-1-5-32-545:(R)"])
            .status()
            .unwrap();
        assert!(status.success());
    }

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
        grant_users_read(&store.dir().join("machine.cred"));
        assert!(
            store
                .load("machine.cred", "checklist-machine-v1", 64 * 1024)
                .is_err()
        );

        drop(store);
        fs::remove_dir_all(&dir).unwrap();
    }
}
