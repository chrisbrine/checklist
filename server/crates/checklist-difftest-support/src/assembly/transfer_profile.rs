//! Synthetic qualification input for the disposable assembled fixture only.
//! Its route checks qualify this fixture, not a deployed Caddy/edge/Garage profile.
use super::http::required_path;
use checklist_domain::identity::Digest;
use checklist_store_core::Identity;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};
use uuid::Uuid;

const ROOT: &str = "/run/checklist-transfer-qualification";

pub fn configure(command: &mut Command, identity: Identity) {
    let profile = profile(command);
    let digest = Digest::hash(&serde_json::to_vec(&profile).unwrap());
    let receipt = receipt(&profile, digest, identity);
    let path = provision(&receipt);
    command
        .env(
            "CHECKLIST_SERVER_TRANSFER_PROFILE_SHA256",
            digest.to_string(),
        )
        .env("CHECKLIST_SERVER_TRANSFER_QUALIFICATION_FILE", path);
}

fn profile(command: &Command) -> Value {
    static BUILDS: OnceLock<(String, String)> = OnceLock::new();
    let (server, edge) = BUILDS.get_or_init(|| {
        (
            file_digest(Path::new(command.get_program())),
            file_digest(&env::current_exe().expect("assembled fixture executable")),
        )
    });
    json!({
        "fixture_schema": "checklist-assembled-transfer-profile/1",
        "server_sha256": server,
        "edge_sha256": edge,
        "garage_image_id": env::var("CHECKLIST_3I_GARAGE_IMAGE_ID")
            .expect("gate must pin the actual disposable Garage image ID"),
        "garage_config_sha256": file_digest(&required_path("CHECKLIST_3I_GARAGE_CONFIG")),
        "tls_certificate_sha256": file_digest(Path::new(&setting(command, "TLS_CERTIFICATE_FILE"))),
        "transfer_origin": setting(command, "TRANSFER_ORIGIN"),
        "s3_endpoint": setting(command, "S3_ENDPOINT"),
        "s3_region": setting(command, "S3_REGION"),
        "s3_bucket": setting(command, "S3_BUCKET"),
        "s3_export_bucket": setting(command, "S3_EXPORT_BUCKET"),
    })
}

fn receipt(profile: &Value, digest: Digest, identity: Identity) -> Value {
    let mut receipt = json!({
        "schema": "checklist-transfer-qualification/1",
        "outcome": "passed",
        "profile_sha256": digest,
        "server_id": identity.server_id,
        "store_incarnation": identity.incarnation,
    });
    for field in [
        "transfer_origin",
        "s3_endpoint",
        "s3_region",
        "s3_bucket",
        "s3_export_bucket",
    ] {
        receipt[field] = profile[field].clone();
    }
    receipt
}

fn provision(receipt: &Value) -> PathBuf {
    let root = Path::new(ROOT);
    assert_protected(root.parent().unwrap());
    match fs::DirBuilder::new().mode(0o755).create(root) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => panic!("root-run assembled fixture must provision {ROOT}: {error}"),
    }
    assert_protected(root);
    let directory = root.join(Uuid::new_v4().to_string());
    fs::DirBuilder::new()
        .mode(0o755)
        .create(&directory)
        .expect("create protected disposable receipt directory");
    let path = directory.join("receipt.json");
    let bytes = serde_json::to_vec(receipt).unwrap();
    assert!(bytes.len() <= 4096);
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o444)
        .open(&path)
        .expect("create root-owned disposable transfer receipt")
        .write_all(&bytes)
        .expect("write exact transfer receipt");
    assert_protected(&path);
    path
}

fn assert_protected(path: &Path) {
    for ancestor in path.ancestors() {
        let metadata = fs::symlink_metadata(ancestor).expect("protected receipt ancestor");
        assert!(
            (metadata.is_file() || metadata.is_dir())
                && metadata.uid() == 0
                && metadata.mode() & 0o022 == 0,
            "assembled transfer receipt requires a root-owned, non-writable path: {}",
            ancestor.display()
        );
    }
}

fn setting(command: &Command, suffix: &str) -> String {
    let key = format!("CHECKLIST_SERVER_{suffix}");
    command
        .get_envs()
        .find_map(|(name, value)| (name == key.as_str()).then_some(value).flatten())
        .and_then(|value| value.to_str())
        .unwrap_or_else(|| panic!("assembled fixture requires {key}"))
        .to_owned()
}

fn file_digest(path: &Path) -> String {
    let mut file = fs::File::open(path).expect("open exact assembled profile component");
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .expect("hash assembled profile component");
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Digest::from_slice(digest.finish().as_ref())
        .unwrap()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_binds_every_backend_field_and_recovered_store_incarnation() {
        let profile = json!({
            "transfer_origin": "https://127.0.0.1:3001",
            "s3_endpoint": "http://127.0.0.1:3002",
            "s3_region": "us-east-1",
            "s3_bucket": "checklist-managed",
            "s3_export_bucket": "checklist-exports",
        });
        let digest = Digest::hash(b"exact fixture builds and configuration");
        let identity = Identity {
            server_id: Uuid::from_u128(1),
            incarnation: Uuid::from_u128(2),
        };
        let original = receipt(&profile, digest, identity);
        assert_eq!(original.as_object().unwrap().len(), 10);
        assert_eq!(original["schema"], "checklist-transfer-qualification/1");
        assert_eq!(original["outcome"], "passed");
        assert_eq!(original["profile_sha256"], digest.to_string());
        assert_eq!(original["server_id"], identity.server_id.to_string());
        assert_eq!(
            original["store_incarnation"],
            identity.incarnation.to_string()
        );
        for (field, value) in profile.as_object().unwrap() {
            assert_eq!(&original[field], value, "{field}");
        }
        let recovered = Identity {
            incarnation: Uuid::from_u128(3),
            ..identity
        };
        let updated = receipt(&profile, digest, recovered);
        assert_eq!(
            updated["store_incarnation"],
            recovered.incarnation.to_string()
        );
        assert_ne!(original, updated);
    }
}
