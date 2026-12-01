use std::{env, net::SocketAddr};

pub struct Config {
    pub listen_addr: SocketAddr,
    pub database_url: String,
    pub s3_endpoint: String,
    pub s3_region: String,
    pub s3_bucket: String,
    pub s3_access_key: String,
    pub s3_secret_key: String,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let listen_addr = match env::var("CHECKLIST_LISTEN_ADDR") {
            Ok(value) => value,
            Err(env::VarError::NotPresent) => "127.0.0.1:8080".into(),
            Err(env::VarError::NotUnicode(_)) => return Err("invalid CHECKLIST_LISTEN_ADDR".into()),
        };
        Ok(Self {
            listen_addr: listen_addr
                .parse()
                .map_err(|_| "CHECKLIST_LISTEN_ADDR must be a socket address")?,
            database_url: required("CHECKLIST_DATABASE_URL")?,
            s3_endpoint: required("CHECKLIST_S3_ENDPOINT")?,
            s3_region: required("CHECKLIST_S3_REGION")?,
            s3_bucket: required("CHECKLIST_S3_BUCKET")?,
            s3_access_key: required("CHECKLIST_S3_ACCESS_KEY")?,
            s3_secret_key: required("CHECKLIST_S3_SECRET_KEY")?,
        })
    }
}

fn required(name: &str) -> Result<String, String> {
    match env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(format!("{name} must be set and nonempty")),
    }
}
