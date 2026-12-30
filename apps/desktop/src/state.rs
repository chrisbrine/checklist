use crate::platform::private::Directory;
use anyhow::{Context, Result, ensure};
use checklist_desktop_core::{AppConfig, UpdateStream, WindowGeometry};
use ring::{
    aead::{Aad, LessSafeKey, Nonce},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use zeroize::Zeroizing;

pub fn profile(smoke: bool) -> Result<PathBuf> {
    if smoke {
        return Ok(std::env::temp_dir().join(format!("desktop-{}", uuid::Uuid::new_v4())));
    }
    let name = if cfg!(target_os = "linux") {
        "checklist"
    } else {
        "Checklist"
    };
    Ok(dirs::config_dir()
        .context("no configuration directory")?
        .join(name))
}

pub fn configure(
    dir: &Directory,
    server: Option<&str>,
    stream: Option<UpdateStream>,
) -> Result<AppConfig> {
    let config = match dir.read("desktop.json")? {
        Some(bytes) => serde_json::from_slice::<AppConfig>(&bytes)?,
        None => AppConfig::new(
            server.context("supply --server on first run")?,
            stream.unwrap_or_default(),
            WindowGeometry::default(),
        )?,
    };
    config.validate()?;
    ensure!(
        server.is_none_or(|s| s == config.origin()),
        "server does not match paired origin"
    );
    Ok(config.with_update_stream(stream.unwrap_or(config.update_stream())))
}

pub struct State {
    dir: Arc<Directory>,
    config: Mutex<AppConfig>,
    key: LessSafeKey,
    _lock: std::fs::File,
}

impl State {
    pub fn new(
        dir: Arc<Directory>,
        config: AppConfig,
        key: LessSafeKey,
        lock: std::fs::File,
    ) -> Result<Self> {
        dir.write("desktop.json", &serde_json::to_vec(&config)?)?;
        Ok(Self {
            dir,
            config: Mutex::new(config),
            key,
            _lock: lock,
        })
    }

    #[cfg(checklist_mac_bundle)]
    pub fn activate(&mut self, key: &[u8]) -> Result<()> {
        use ring::aead::{AES_256_GCM, UnboundKey};
        ensure!(self.dir.read("binding")?.is_none(), "profile already bound");
        self.key = LessSafeKey::new(
            UnboundKey::new(&AES_256_GCM, key)
                .map_err(|_| anyhow::anyhow!("missing journal key"))?,
        );
        Ok(())
    }

    pub fn folder(&self) -> &std::path::Path {
        &self.dir.path
    }

    pub fn config(&self) -> AppConfig {
        self.config.lock().expect("config mutex").clone()
    }

    pub fn update(&self, change: impl FnOnce(&AppConfig) -> Result<AppConfig>) -> Result<()> {
        let mut guard = self.config.lock().expect("config mutex");
        let next = change(&guard)?;
        self.dir
            .write("desktop.json", &serde_json::to_vec(&next)?)?;
        *guard = next;
        Ok(())
    }

    fn aad(&self, name: &str) -> Aad<Vec<u8>> {
        Aad::from(format!("{}:{name}", self.config().origin()).into_bytes())
    }

    pub fn store(&self, name: &str, value: &impl Serialize) -> Result<()> {
        let mut nonce = [0u8; 12];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| anyhow::anyhow!("nonce generation failed"))?;
        let mut data = Zeroizing::new(serde_json::to_vec(value)?);
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                self.aad(name),
                &mut *data,
            )
            .map_err(|_| anyhow::anyhow!("encryption failed"))?;
        self.dir
            .write(name, &[nonce.as_slice(), data.as_slice()].concat())?;
        Ok(())
    }

    pub fn load<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let Some(bytes) = self.dir.read(name)? else {
            return Ok(None);
        };
        let mut bytes = Zeroizing::new(bytes);
        let (nonce, body) = bytes
            .split_at_mut_checked(12)
            .context("damaged local record")?;
        let clear = self
            .key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce.try_into()?),
                self.aad(name),
                body,
            )
            .map_err(|_| anyhow::anyhow!("local record authentication failed"))?;
        Ok(Some(serde_json::from_slice(clear)?))
    }
}
