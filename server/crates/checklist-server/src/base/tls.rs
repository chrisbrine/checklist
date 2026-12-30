use super::settings::{PEM_BYTES, Settings, read_file};
use axum_server::tls_rustls::RustlsConfig;
use rustls::{
    client::verify_server_name,
    pki_types::{CertificateDer, ServerName, pem::PemObject},
    server::ParsedCertificate,
};
use std::{path::PathBuf, sync::Arc};

#[derive(Clone)]
struct TlsFiles {
    cert: PathBuf,
    key: PathBuf,
    name: ServerName<'static>,
}

pub(super) async fn configure(settings: &Settings) -> Result<Option<RustlsConfig>, &'static str> {
    let (Some(cert), Some(key)) = (&settings.tls_certificate_file, &settings.tls_key_file) else {
        return Ok(None);
    };
    let raw = settings
        .authority
        .as_ref()
        .ok_or("client authority is required")?
        .0
        .host();
    let host = raw
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(raw);
    let name = ServerName::try_from(host.to_owned()).map_err(|_| "invalid TLS server name")?;
    let files = TlsFiles {
        cert: cert.clone(),
        key: key.clone(),
        name,
    };
    let tls = files.load().await?;
    #[cfg(unix)]
    reload_on_signal(files, tls.clone())?;
    Ok(Some(tls))
}

impl TlsFiles {
    async fn load(&self) -> Result<RustlsConfig, &'static str> {
        let files = self.clone();
        let (cert, key) = tokio::task::spawn_blocking(move || {
            Ok::<_, std::io::Error>((
                read_file(&files.cert, PEM_BYTES, false)?,
                read_file(&files.key, PEM_BYTES, true)?,
            ))
        })
        .await
        .map_err(|_| "could not load TLS files")?
        .map_err(|_| "could not read TLS certificate or key")?;
        // Check the leaf from the same file snapshot used to build the replacement.
        let leaf = CertificateDer::from_pem_slice(&cert).map_err(|_| "invalid TLS certificate")?;
        let leaf = ParsedCertificate::try_from(&leaf).map_err(|_| "invalid TLS certificate")?;
        verify_server_name(&leaf, &self.name)
            .map_err(|_| "TLS certificate does not cover client authority")?;
        let tls = RustlsConfig::from_pem(cert, key)
            .await
            .map_err(|_| "invalid TLS certificate or key")?;
        let mut config = (*tls.get_inner()).clone();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(RustlsConfig::from_config(Arc::new(config)))
    }
}

#[cfg(unix)]
fn reload_on_signal(files: TlsFiles, config: RustlsConfig) -> Result<(), &'static str> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut reload =
        signal(SignalKind::hangup()).map_err(|_| "could not install certificate reload signal")?;
    tokio::spawn(async move {
        while reload.recv().await.is_some() {
            reload_once(&files, &config).await;
        }
    });
    Ok(())
}

#[cfg(unix)]
async fn reload_once(files: &TlsFiles, config: &RustlsConfig) {
    if let Ok(replacement) = files.load().await {
        config.reload_from_config(replacement.get_inner());
        tracing::info!("TLS certificate reloaded");
    } else {
        log_tls_reload_refused();
    }
}

#[cfg(unix)]
fn log_tls_reload_refused() {
    tracing::error!("TLS certificate reload refused");
}
