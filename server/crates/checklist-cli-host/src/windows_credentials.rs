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

impl WindowsCredentialStore {
    /// Only the default profile owns the parent. A custom path owns just its leaf.
    pub fn open(dir: impl Into<Option<PathBuf>>) -> io::Result<Self> {
        let Some(dir) = dir.into() else {
            let profile = env::var_os("LOCALAPPDATA")
                .or_else(|| env::var_os("USERPROFILE"))
                .ok_or(ErrorKind::NotFound)?;
            return Self::open_default(Path::new(&profile));
        };
        dir.file_name().ok_or(ErrorKind::InvalidInput)?;
        let _parent = open_canonical_root(dir.parent().ok_or(ErrorKind::InvalidInput)?)?;
        Self::pin(dir, None)
    }

    fn open_default(profile: &Path) -> io::Result<Self> {
        let _profile = open_canonical_root(profile)?;
        let app = pin_private_dir(&profile.join("Checklist"))?;
        Self::pin(profile.join(STORE_PATH), Some(app))
    }

    fn pin(dir: PathBuf, app: Option<File>) -> io::Result<Self> {
        let credentials = pin_private_dir(&dir)?;
        Ok(Self {
            dir,
            app,
            credentials,
        })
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
        crate::validate_credential_name(name)?;
        self.verify_directories()?;
        let protected = protect_bytes(plaintext, Some(purpose.as_bytes()))?;
        write_private_file(&self.dir, name, &[MAGIC, &protected].concat())
    }

    /// Read a private credential file (verifying non-reparse, single-link, user-only DACL) and
    /// decrypt with DPAPI using `purpose`.
    pub fn load(&self, name: &str, purpose: &str, max_bytes: u64) -> io::Result<Vec<u8>> {
        crate::validate_credential_name(name)?;
        self.verify_directories()?;
        // Bound the encrypted envelope separately from the caller's plaintext limit.
        let raw = read_private_file(&self.dir.join(name), max_bytes.saturating_add(4096))?;
        let ciphertext = raw.strip_prefix(MAGIC).ok_or(ErrorKind::InvalidData)?;
        let mut bytes = unprotect_bytes(ciphertext, Some(purpose.as_bytes()))?;
        if bytes.len() as u64 > max_bytes {
            checklist_client::commands::zeroize_bytes(&mut bytes);
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    }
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
        assert!(WindowsCredentialStore::open_default(&profile).is_err());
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
            assert!(WindowsCredentialStore::open_default(&profile).is_err());
            assert!(WindowsCredentialStore::open(Some(dir.clone())).is_err());
            assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
            fs::remove_dir(link).unwrap();
        }
        fs::remove_dir_all(profile).unwrap();
    }

    fn security_descriptor(path: &Path) -> Vec<u8> {
        let output = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "(Get-Acl -LiteralPath $env:CL_TEST_DIR -ErrorAction Stop).Sddl",
            ])
            .env("CL_TEST_DIR", path)
            .output()
            .unwrap();
        assert!(output.status.success() && !output.stdout.is_empty());
        output.stdout
    }

    #[test]
    fn custom_profile_suffix_preserves_parent_dacl_on_success_and_refusal() {
        let root = env::temp_dir().join(format!("cl-custom-{}", Uuid::new_v4()));
        let dir = root.join(STORE_PATH);
        let parent = dir.parent().unwrap();
        fs::create_dir_all(parent).unwrap();
        grant_users_read(parent);
        let before = security_descriptor(parent);
        let open = || WindowsCredentialStore::open(Some(dir.clone()));
        let store = open().unwrap();
        store.save("token", "test", b"test").unwrap();
        assert_eq!(store.load("token", "test", 4).unwrap(), b"test");
        assert!(store.load("token", "test", 3).is_err());
        drop(store);
        assert_eq!(security_descriptor(parent), before);

        fs::rename(&dir, root.join("saved")).unwrap();
        fs::write(&dir, b"invalid leaf").unwrap();
        assert!(open().is_err());
        assert_eq!(security_descriptor(parent), before);
        fs::remove_dir_all(root).unwrap();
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
        store
            .save("machine.cred", "checklist-machine-v1", secret)
            .unwrap();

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
        assert!(
            store
                .save("../escape", "checklist-machine-v1", secret)
                .is_err()
        );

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
