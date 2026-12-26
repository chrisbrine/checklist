//! Shared file-permission and loopback TLS helpers for integration tests.

use std::path::{Path, PathBuf};

use axum_server::tls_rustls::RustlsConfig;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use uuid::Uuid;

pub(crate) struct TempDirGuard {
    pub(crate) path: PathBuf,
}

impl TempDirGuard {
    pub(crate) fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(crate) fn write_mode_file(path: &Path, bytes: &[u8], mode: u32) {
    std::fs::write(path, bytes).expect("write test file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .expect("set file mode");
    }
}

pub(crate) async fn make_loopback_tls() -> (RustlsConfig, Vec<u8>) {
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().expect("ca key");
    let issuer = CertifiedIssuer::self_signed(ca_params, ca_key).expect("ca issuer");
    let ca_pem = issuer.pem().into_bytes();
    let leaf_key = KeyPair::generate().expect("leaf key");
    let leaf_params = CertificateParams::new(vec!["127.0.0.1".to_owned()]).expect("leaf params");
    let cert = leaf_params
        .signed_by(&leaf_key, &issuer)
        .expect("sign leaf");
    let tls = RustlsConfig::from_pem(
        cert.pem().into_bytes(),
        leaf_key.serialize_pem().into_bytes(),
    )
    .await
    .expect("rustls config");
    (tls, ca_pem)
}
