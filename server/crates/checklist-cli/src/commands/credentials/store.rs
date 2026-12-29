#[cfg(unix)]
use super::super::unix_credentials::UnixCredentialStore as Store;
use super::Credentials;
#[cfg(windows)]
use checklist_cli_host::WindowsCredentialStore as Store;
use checklist_client::commands::zeroize_bytes;
use std::io::{self, Read};

const BEARER: &str = "checklist-access-token";
const MAX_BEARER: usize = 8192;
const MAX_SECRET: usize = 32 * 1024;

fn open() -> io::Result<Store> {
    #[cfg(unix)]
    return Store::open();
    #[cfg(windows)]
    return Store::open(None);
}

struct Secret(Vec<u8>);

impl Drop for Secret {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.0);
    }
}

impl Secret {
    fn bearer(&self) -> io::Result<&str> {
        let token = std::str::from_utf8(&self.0)
            .map_err(|_| io::Error::other("invalid bearer token"))?
            .trim_end_matches(['\r', '\n']);
        if token.is_empty()
            || token.len() > MAX_BEARER
            || !token.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(io::Error::other(
                "invalid bearer token (maximum 8192 bytes)",
            ));
        }
        Ok(token)
    }
}

pub(crate) fn run(action: Credentials) -> io::Result<()> {
    let store = open()?;
    let status = match action {
        Credentials::Verify => "Verified",
        Credentials::Save { name, purpose } => {
            let mut secret = Secret(Vec::with_capacity(MAX_SECRET + 1));
            io::stdin()
                .lock()
                .take((MAX_SECRET + 1) as u64)
                .read_to_end(&mut secret.0)?;
            if secret.0.is_empty() || secret.0.len() > MAX_SECRET {
                return Err(io::Error::other("expected 1 to 32768 bytes on stdin"));
            }
            let bytes = if purpose == BEARER {
                secret.bearer()?.as_bytes()
            } else {
                &secret.0
            };
            store.save(&name, &purpose, bytes)?;
            "Saved"
        }
    };
    println!("{status} {}", store.dir().display());
    Ok(())
}

pub(crate) fn load_bearer(name: &str) -> io::Result<String> {
    let bytes = open()?
        .load(name, BEARER, MAX_BEARER as u64)
        .map_err(|_| io::Error::other("cannot load private bearer credential"))?;
    Secret(bytes).bearer().map(str::to_owned)
}
