use super::fixture::{manifest_dir, python, workspace};
use checklist_store_core::{Identity, InitialMode};
use checklist_store_records::importer::{
    ApprovedBundle, CaptureProof, Destination, ImportStorage, Importer, digest, hex,
};
use checklist_store_runtime::Store;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgConnectOptions};
use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
};
use uuid::Uuid;

const GATE_VARS: &[&str] = &[
    "CHECKLIST_TEST_DATABASE_URL",
    "CHECKLIST_TEST_S3_ADDR",
    "CHECKLIST_TEST_S3_SCRATCH_DIR",
    "CHECKLIST_5B_SHIM",
    "CHECKLIST_7AB_S3_ACCESS",
    "CHECKLIST_7AB_S3_SECRET",
    "CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN",
    "CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN_TOKEN_FILE",
];

fn has_boto3() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        Command::new("python3")
            .args(["-B", "-c", "import boto3"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

fn missing_gate_requirement() -> Option<String> {
    for var in GATE_VARS {
        if env::var_os(var).is_none_or(|v| v.is_empty()) {
            return Some(format!("{var} unset"));
        }
    }
    if !Path::new(&env::var_os("CHECKLIST_TEST_S3_SCRATCH_DIR").unwrap()).is_dir() {
        return Some("CHECKLIST_TEST_S3_SCRATCH_DIR is not an existing directory".to_owned());
    }
    for var in [
        "CHECKLIST_5B_SHIM",
        "CHECKLIST_MOVE_FIXTURE_GARAGE_ADMIN_TOKEN_FILE",
    ] {
        if !Path::new(&env::var_os(var).unwrap()).is_file() {
            return Some(format!("{var} is not an existing file"));
        }
    }
    if !has_boto3() {
        return Some("python3 boto3 unavailable".to_owned());
    }
    None
}

fn require_gate(case: &str) -> Option<PgConnectOptions> {
    if let Some(reason) = missing_gate_requirement() {
        if env::var_os("CHECKLIST_GATE_RUN_DIR").is_some() {
            panic!("move_verify destination ({case}) missing gate prerequisite: {reason}");
        }
        let _ = writeln!(
            io::stderr(),
            "move_verify destination skipped ({case}): {reason}"
        );
        return None;
    }
    Some(
        env::var("CHECKLIST_TEST_DATABASE_URL")
            .unwrap()
            .parse()
            .unwrap(),
    )
}

pub(crate) async fn run_destination(case: &str, source: &str) {
    let Some(base) = require_gate(case) else {
        return;
    };
    assert_eq!(base.get_host(), "127.0.0.1");
    assert_eq!(base.get_database(), Some("checklist_2b"));
    let id = Uuid::new_v4().simple().to_string();
    let name = format!("move_{id}");
    let garage = super::transport::GarageFixture::from_gate(format!("move-{id}"));
    let bucket_id = create_bucket(&garage.bucket);
    let pool = create_database(base, &name).await;
    let root = workspace();
    let identity = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    Store::migrate(&pool, checklist_store_migrations::migrator())
        .await
        .unwrap();
    Store::initialize(&pool, identity, InitialMode::Importing)
        .await
        .unwrap();
    if source == "exportable-event-defaults" {
        configure_event_defaults(&pool).await;
    }
    let profile = project(pool, &root, identity, source, &garage).await;
    let file = root.join("profile.json");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)
        .unwrap()
        .write_all(&serde_json::to_vec(&profile).unwrap())
        .unwrap();
    let result = python(case)
        .env("CHECKLIST_MOVE_VERIFY_L2_PROFILE", &file)
        .env("CHECKLIST_MOVE_FIXTURE_EXE", env::current_exe().unwrap())
        .env("CHECKLIST_MOVE_FIXTURE_DATABASE", name)
        .env("CHECKLIST_MOVE_FIXTURE_BUCKET", &garage.bucket)
        .status()
        .unwrap();
    checked(
        garage_fixture().args(["delete", &bucket_id, &garage.endpoint, &garage.bucket]),
        "discard disposable verification bucket",
    );
    assert!(
        result.success(),
        "disposable move verification fixture {case} failed"
    );
}

async fn configure_event_defaults(pool: &PgPool) {
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT to_regclass('checklist.events_2026_12') IS NULL")
            .fetch_one(pool)
            .await
            .unwrap(),
        "the fixture event month must be absent at provisioning"
    );
    sqlx::raw_sql(
        "GRANT USAGE, CREATE ON SCHEMA checklist TO pg_database_owner;
         GRANT REFERENCES ON checklist.event_ids,checklist.projects TO pg_database_owner;
         ALTER TABLE checklist.events OWNER TO pg_database_owner;
         ALTER DEFAULT PRIVILEGES FOR ROLE pg_database_owner GRANT SELECT ON TABLES TO PUBLIC;
         ALTER DEFAULT PRIVILEGES FOR ROLE pg_database_owner
             REVOKE DELETE ON TABLES FROM pg_database_owner;
         ALTER DEFAULT PRIVILEGES FOR ROLE pg_database_owner IN SCHEMA checklist
             GRANT SELECT, UPDATE ON TABLES TO PUBLIC",
    )
    .execute(pool)
    .await
    .unwrap();
}

fn garage_fixture() -> Command {
    let root = manifest_dir();
    let mut command = Command::new("python3");
    command
        .arg("-B")
        .arg(root.join("fixtures/7Ac/fixture_garage.py"))
        .env("PYTHONPATH", root.join("src/move_verify"));
    command
}

fn create_bucket(bucket: &str) -> String {
    let created = garage_fixture().args(["create", bucket]).output().unwrap();
    assert!(
        created.status.success(),
        "create an empty verification fixture bucket ({}): {}",
        created.status,
        String::from_utf8_lossy(&created.stderr)
    );
    let bucket_id = std::str::from_utf8(&created.stdout).unwrap().trim();
    assert!(bucket_id.len() == 64 && bucket_id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    bucket_id.to_owned()
}

async fn create_database(base: PgConnectOptions, name: &str) -> PgPool {
    let admin = PgPool::connect_with(base.clone()).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    PgPool::connect_with(base.database(name)).await.unwrap()
}

fn checked(command: &mut Command, purpose: &str) {
    assert!(
        command.stdout(Stdio::null()).status().unwrap().success(),
        "{purpose}"
    );
}

fn export(root: &Path, case: &str) -> PathBuf {
    let source = root.join("source");
    let output = root.join("bundle");
    let generator = manifest_dir().join("fixtures/7Ab/make_projection.py");
    checked(
        Command::new("python3")
            .args(["-B"])
            .arg(generator)
            .arg(&source)
            .arg(case),
        "generate sealed source",
    );
    let fence = source.join("fence.json");
    checked(
        Command::new(env::var_os("CHECKLIST_5B_SHIM").expect("synthetic gate exporter"))
            .args(["move", "export", "--capture"])
            .arg(source.join("capture"))
            .arg("--fence")
            .arg(&fence)
            .arg("--fence-sha256")
            .arg(hex(&digest(&fs::read(&fence).unwrap())))
            .arg("--output")
            .arg(&output)
            .args(["--exporter-build", "7Ac-destination-fixture"]),
        "export sealed source",
    );
    output
}

async fn project(
    pool: PgPool,
    root: &Path,
    identity: Identity,
    case: &str,
    garage: &super::transport::GarageFixture,
) -> Value {
    let bundle = export(root, case);
    let capture = root.join("source/capture");
    let fence = root.join("source/fence.json");
    let capture_manifest = capture.join("manifest.json");
    let manifest_digest = digest(&fs::read(bundle.join("manifest.json")).unwrap());
    let fence_digest = digest(&fs::read(&fence).unwrap());
    let destination = Destination {
        server: identity.server_id,
        incarnation: identity.incarnation,
        build: digest(b"7Ac disposable destination fixture"),
    };
    let objects = ImportStorage::connect(
        &garage.endpoint,
        "us-east-1",
        &garage.access,
        &garage.secret,
        None,
        &garage.bucket,
    )
    .unwrap();
    let importer = Importer::open(
        pool,
        objects,
        destination,
        ApprovedBundle {
            path: &bundle,
            manifest_digest,
        },
        CaptureProof {
            manifest: &capture_manifest,
            fence: &fence,
            approved_fence_digest: fence_digest,
        },
        128 * 1024 * 1024,
    )
    .unwrap();
    importer
        .project()
        .await
        .expect("project exact 7Ac synthetic capture");
    let verifier = digest(b"7Ac assembled Python verification fixture");
    let (run, binding) = importer.begin_verification(verifier).await.unwrap();
    json!({
        "synthetic_disposable": true, "scratch": root, "capture": capture, "bundle": bundle, "fence": fence,
        "fence_sha256": hex(&fence_digest), "manifest_sha256": hex(&manifest_digest), "timeout_seconds": 120,
        "destination": {"server": identity.server_id, "incarnation": identity.incarnation,
          "build": hex(&destination.build), "endpoint": garage.endpoint, "region": "us-east-1", "bucket": garage.bucket},
        "fixture_identity": {"run_id": run, "verifier_build": hex(&verifier), "binding": hex(&binding)}
    })
}
