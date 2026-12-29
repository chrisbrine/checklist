use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    net::SocketAddr,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

pub(super) struct ProcessFiles(PathBuf);

impl ProcessFiles {
    pub(super) fn new() -> Self {
        let work = std::env::var_os("CHECKLIST_SERVER_BASE_WORK")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = work.join(format!(
            "server-base-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir_all(&work).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub(super) fn put(&self, name: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(name);
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .unwrap()
            .write_all(contents.as_ref())
            .unwrap();
        path
    }

    pub(super) fn logs(&self) -> File {
        File::create(self.path("server.log")).unwrap()
    }

    pub(super) fn configure(
        &self,
        command: &mut Command,
        client: SocketAddr,
        operator: SocketAddr,
        postgres: SocketAddr,
        s3: SocketAddr,
    ) {
        command
            .env_clear()
            .env("CHECKLIST_SERVER_PROFILE", "local_http")
            .env("CHECKLIST_SERVER_LISTEN_ADDR", client.to_string())
            .env(
                "CHECKLIST_SERVER_OPERATOR_LISTEN_ADDR",
                operator.to_string(),
            )
            .env(
                "CHECKLIST_SERVER_DATABASE_URL_FILE",
                self.put(
                    "postgres",
                    format!("postgresql://fixture:fixture@{postgres}/fixture\n"),
                ),
            )
            .env("CHECKLIST_SERVER_S3_ENDPOINT", format!("http://{s3}"))
            .env("CHECKLIST_SERVER_S3_BUCKET", "fixture-bucket")
            .env(
                "CHECKLIST_SERVER_S3_ACCESS_KEY_FILE",
                self.put("access", "fixture\n"),
            )
            .env(
                "CHECKLIST_SERVER_S3_SECRET_KEY_FILE",
                self.put("secret", "fixture\n"),
            )
            .stdout(self.logs());
    }
}

pub(super) fn toml_path(path: &Path) -> String {
    // Cargo and Linux fixture directories contain no TOML quote characters.
    format!("'{}'", path.display())
}

pub(super) fn http_client_builder() -> reqwest::ClientBuilder {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
}
