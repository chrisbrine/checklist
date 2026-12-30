use super::private::Directory;
use anyhow::Result;
#[cfg(windows)]
use std::path::PathBuf;
use std::sync::Arc;

pub struct Vault {
    #[cfg(not(target_os = "macos"))]
    dir: Arc<Directory>,
    #[cfg(not(windows))]
    account: String,
    #[cfg(target_os = "linux")]
    keyring: bool,
}

#[cfg(target_os = "macos")]
impl Vault {
    pub fn open(_: Arc<Directory>, account: String, _: bool) -> Result<Self> {
        Ok(Self { account })
    }

    pub fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
        use security_framework::passwords::get_generic_password;
        match get_generic_password(
            "org.checklist.desktop.v1",
            &format!("{}.{name}", self.account),
        ) {
            Err(err) if err.code() == -25300 => Ok(None),
            other => Ok(Some(other?)),
        }
    }

    pub fn put(&self, name: &str, data: &[u8]) -> Result<()> {
        security_framework::passwords::set_generic_password(
            "org.checklist.desktop.v1",
            &format!("{}.{name}", self.account),
            data,
        )?;
        Ok(())
    }
}

#[cfg(windows)]
impl Vault {
    pub fn open(dir: Arc<Directory>, _: String, isolated: bool) -> Result<Self> {
        let path: PathBuf = if isolated {
            dir.path.join("dpapi")
        } else {
            dirs::data_local_dir()
                .ok_or_else(|| anyhow::anyhow!("missing local profile"))?
                .join("Checklist")
        };
        Ok(Self {
            dir: Arc::new(Directory::open(path)?),
        })
    }

    pub fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
        use checklist_client_session::win32::dpapi::unprotect_bytes;
        Ok(self
            .dir
            .read(name)?
            .map(|bytes| unprotect_bytes(&bytes, Some(name.as_bytes())))
            .transpose()?)
    }

    pub fn put(&self, name: &str, data: &[u8]) -> Result<()> {
        use checklist_client_session::win32::dpapi::protect_bytes;
        self.dir
            .write(name, &protect_bytes(data, Some(name.as_bytes()))?)?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Vault {
    pub fn open(dir: Arc<Directory>, account: String, isolated: bool) -> Result<Self> {
        let mut vault = Self {
            dir,
            account,
            keyring: false,
        };
        vault.keyring = match vault.dir.read("key-backend")?.as_deref() {
            Some(b"keyring") => true,
            Some(b"file") => false,
            Some(_) => anyhow::bail!("invalid key backend"),
            None => {
                let enabled = !isolated
                    && std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
                    && vault.available();
                vault
                    .dir
                    .write("key-backend", if enabled { b"keyring" } else { b"file" })?;
                enabled
            }
        };
        Ok(vault)
    }

    fn entry(&self, name: &str) -> keyring::Result<keyring::Entry> {
        keyring::Entry::new(
            "org.checklist.desktop.v1",
            &format!("{}.{name}", self.account),
        )
    }

    fn available(&self) -> bool {
        matches!(
            self.entry("probe").and_then(|entry| entry.get_secret()),
            Ok(_) | Err(keyring::Error::NoEntry)
        )
    }

    pub fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
        if !self.keyring {
            return Ok(self.dir.read(name)?);
        }
        match self.entry(name)?.get_secret() {
            Ok(bytes) => Ok(Some(bytes)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub fn put(&self, name: &str, data: &[u8]) -> Result<()> {
        if self.keyring {
            self.entry(name)?.set_secret(data)?
        } else {
            self.dir.write(name, data)?
        }
        Ok(())
    }
}
