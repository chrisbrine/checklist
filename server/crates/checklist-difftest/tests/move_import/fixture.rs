#[path = "../scenario_support/move_capture.rs"]
mod move_capture;
pub(super) use move_capture::file_digest;
use move_capture::{export_typed_legacy, exporter_binary, generate_projection, import_storage};
#[path = "../scenario_support/move_keys.rs"]
mod move_keys;
pub(super) use move_keys::Key;
use move_keys::seed_issuer;

use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::{Identity, InitialMode};
use checklist_store_records::importer::{
    ApprovedBundle, CaptureProof, CutoverApproval, Destination, Digest, Error, IdentityLink,
    ImportStorage, Importer, IndependentVerification, LinkIssuer, RestoreVerification, Signed,
    WorkerLineage, digest, fence_restored_application,
};
use checklist_store_runtime::Store;
use sqlx::{PgPool, postgres::PgConnectOptions};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const PROJECT: &str = "fictional-project";
const WORKER: &str = "fictional-worker";
const SOURCE: &str = "00000000-0000-4000-8000-00000000007b";
const FENCE: &str = "00000000-0000-4000-8000-00000000007f";

pub(super) struct Services {
    db: PgConnectOptions,
    s3: ImportStorage,
    scratch: PathBuf,
}

impl Services {
    pub(super) fn load() -> Option<Self> {
        let Some(database) = std::env::var_os("CHECKLIST_TEST_DATABASE_URL") else {
            eprintln!("move_import skipped: disposable PostgreSQL and Garage are unset");
            return None;
        };
        let db: PgConnectOptions = database.to_str().unwrap().parse().unwrap();
        let s3 = import_storage();
        let scratch = fs::canonicalize(
            std::env::var_os("CHECKLIST_TEST_S3_SCRATCH_DIR").expect("disposable gate directory"),
        )
        .unwrap();
        Some(Self { db, s3, scratch })
    }

    pub(super) async fn target(&self) -> Target {
        // The database name is derived exclusively from a fresh UUID.
        let name = format!("move_{}", Uuid::new_v4().simple());
        let harness = PgPool::connect_with(self.db.clone()).await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&harness)
            .await
            .unwrap();
        let pool = PgPool::connect_with(self.db.clone().database(&name))
            .await
            .unwrap();
        Store::migrate(&pool, checklist_store_migrations::migrator()).await.unwrap();
        let destination = Destination {
            server: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
            build: digest(b"fixture build"),
        };
        Store::initialize(
            &pool,
            Identity {
                server_id: destination.server,
                incarnation: destination.incarnation,
            },
            InitialMode::Importing,
        )
        .await
        .unwrap();
        Target {
            pool,
            destination,
            objects: self.s3.clone(),
            expiry: (OffsetDateTime::now_utc() + Duration::minutes(10))
                .format(&Rfc3339)
                .unwrap(),
        }
    }
}

pub(super) struct Synthetic {
    pub root: PathBuf,
    pub bundle: PathBuf,
    pub fence: PathBuf,
    pub manifest: Digest,
    unchanged: Vec<(PathBuf, Digest)>,
}

impl Synthetic {
    /// A synthetic Swift capture; returns its root and the fence digest.
    fn captured(services: &Services, label: &str) -> (PathBuf, String) {
        let root = services
            .scratch
            .join(format!("7Ab-{label}-{}", Uuid::new_v4()));
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/7Aa/make_capture.py");
        let result = Command::new("python3")
            .arg(fixture)
            .arg(&root)
            .arg("normal")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "synthetic Swift fixture creation failed"
        );
        let fence = String::from_utf8(result.stdout).unwrap().trim().to_owned();
        (root, fence)
    }

    /// The same capture sealed by `checklist move archive` from an owner archive
    /// selection that names the fixture fence's source values.
    pub(super) fn archived(services: &Services) -> Self {
        Self::archive_root(Self::captured(services, "archive").0)
    }

    /// A projection fixture case sealed by `checklist move archive`.
    pub(super) fn archived_projection(services: &Services, case: &str) -> Self {
        let root = services
            .scratch
            .join(format!("7Ab-archive-projection-{}", Uuid::new_v4()));
        generate_projection(&root, case);
        Self::archive_root(root)
    }

    fn archive_root(root: PathBuf) -> Self {
        let selection = selection_of(&root.join("fence.json"));
        let path = root.join("selection.json");
        fs::write(&path, serde_json::to_vec(&selection).unwrap()).unwrap();
        let bundle = root.join("output");
        let result = Command::new(exporter_binary())
            .args(["move", "archive", "--capture"])
            .arg(root.join("capture"))
            .arg("--selection")
            .arg(&path)
            .arg("--output")
            .arg(&bundle)
            .args(["--exporter-build", "7Ab-archive-fixture"])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "fixture archive failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let fence = root.join("fence.json");
        Self::new(
            root,
            bundle,
            fence,
            &["capture/manifest.json", "selection.json"],
        )
    }

    /// An owner archive selection that names this fixture's fence values.
    pub(super) fn fence_selection(&self) -> serde_json::Value {
        selection_of(&self.fence)
    }

    pub(super) fn selection(&self) -> serde_json::Value {
        serde_json::from_slice(&fs::read(self.root.join("selection.json")).unwrap()).unwrap()
    }

    pub(super) fn exported(services: &Services) -> Self {
        let (root, fence_digest) = Self::captured(services, "export");
        let fence = root.join("fence.json");
        let bundle = root.join("output");
        let result = Command::new(exporter_binary())
            .args(["move", "export", "--capture"])
            .arg(root.join("capture"))
            .arg("--fence")
            .arg(&fence)
            .arg("--fence-sha256")
            .arg(fence_digest)
            .arg("--output")
            .arg(&bundle)
            .args(["--exporter-build", "7Ab-7Aa-fixture"])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "fixture export failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        Self::new(
            root,
            bundle,
            fence,
            &[
                "capture/database.sqlite",
                "capture/manifest.json",
                "capture/managed/objects/synthetic.txt",
            ],
        )
    }

    pub(super) fn projection(services: &Services, case: &str) -> Self {
        let root = services
            .scratch
            .join(format!("7Ab-projection-{}", Uuid::new_v4()));
        generate_projection(&root, case);
        if case.starts_with("exportable") {
            let fence = root.join("fence.json");
            let bundle = export_typed_legacy(&root);
            return Self::new(
                root,
                bundle,
                fence,
                &[
                    "capture/database.sqlite",
                    "capture/manifest.json",
                    "capture/managed/objects/test.txt",
                ],
            );
        }
        Self::new(
            root.clone(),
            root.join("bundle"),
            root.join("fence.json"),
            &["bundle/manifest.json"],
        )
    }

    fn new(root: PathBuf, bundle: PathBuf, fence: PathBuf, prove: &[&str]) -> Self {
        let manifest = file_digest(&bundle.join("manifest.json"));
        let unchanged = prove
            .iter()
            .map(|name| root.join(name))
            .chain([fence.clone()])
            .map(|path| {
                let original = file_digest(&path);
                (path, original)
            })
            .collect();
        Self {
            root,
            bundle,
            fence,
            manifest,
            unchanged,
        }
    }

    pub(super) fn verify_source_unchanged(&self) {
        for (path, original) in &self.unchanged {
            assert_eq!(
                file_digest(path),
                *original,
                "synthetic source file changed"
            );
        }
    }

    pub(super) async fn promote(
        &self,
        importer: &Importer,
        verifier: &Key,
        proof: &Signed<IndependentVerification>,
        approval: &Signed<CutoverApproval>,
    ) -> Result<(), Error> {
        importer
            .promote(verifier.public(), &self.fence, None, proof, approval)
            .await
    }
}

pub(super) struct Target {
    pub pool: PgPool,
    pub destination: Destination,
    pub objects: ImportStorage,
    expiry: String,
}

impl Target {
    pub(super) fn open(&self, fixture: &Synthetic) -> Importer {
        self.open_with_digest(fixture, fixture.manifest).unwrap()
    }

    pub(super) fn open_with_budget(&self, fixture: &Synthetic, budget: i64) -> Importer {
        self.open_with_inputs(
            fixture,
            fixture.manifest,
            &fixture.fence,
            budget,
            self.objects.clone(),
        )
        .unwrap()
    }

    pub(super) fn open_with_digest(
        &self,
        fixture: &Synthetic,
        digest: Digest,
    ) -> checklist_store_records::importer::Result<Importer> {
        self.open_with_inputs(
            fixture,
            digest,
            &fixture.fence,
            1024 * 1024 * 1024,
            self.objects.clone(),
        )
    }

    pub(super) fn open_with_inputs(
        &self,
        fixture: &Synthetic,
        digest: Digest,
        fence: &Path,
        budget: i64,
        storage: ImportStorage,
    ) -> checklist_store_records::importer::Result<Importer> {
        Importer::open(
            self.pool.clone(),
            storage,
            self.destination,
            ApprovedBundle {
                path: &fixture.bundle,
                manifest_digest: digest,
            },
            CaptureProof {
                manifest: &fixture.root.join("capture/manifest.json"),
                fence,
                approved_fence_digest: file_digest(fence),
            },
            budget,
        )
    }

    /// Open an archive bundle with `selection` written to a new file, which the
    /// importer pins as it pins an operator fence.
    pub(super) fn open_archive(
        &self,
        fixture: &Synthetic,
        selection: &serde_json::Value,
    ) -> checklist_store_records::importer::Result<Importer> {
        let path = fixture
            .root
            .join(format!("selection-{}.json", Uuid::new_v4()));
        fs::write(&path, serde_json::to_vec(selection).unwrap()).unwrap();
        let digest = fixture.manifest;
        self.open_with_inputs(fixture, digest, &path, 1 << 30, self.objects.clone())
    }

    pub(super) async fn scalar<T>(&self, sql: &str) -> T
    where
        T: for<'row> sqlx::Decode<'row, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    pub(super) async fn mode(&self) -> String {
        self.scalar("SELECT admission_mode FROM checklist.installation")
            .await
    }

    pub(super) async fn seed_owner(&self, owner: &Key) {
        seed_issuer(
            &self.pool,
            "fictional-owner-device",
            "fictional-owner",
            "owner_device",
            owner,
            "owner_signing",
        )
        .await;
    }

    pub(super) async fn seed_worker(&self, machine: &Key) {
        seed_issuer(
            &self.pool,
            "fictional-machine",
            "fictional-machine",
            "machine",
            machine,
            "machine_attestation",
        )
        .await;
        sqlx::query(
            "INSERT INTO checklist.issuer_bindings (id,principal,kind,generation,created_at)
             VALUES ('fictional-worker','fictional-worker','agent_session',2,clock_timestamp())",
        )
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::raw_sql(
            "INSERT INTO checklist.identity_machines (issuer_id,providers)
               VALUES ('fictional-machine','[\"codex\"]');
             INSERT INTO checklist.workspace_grants (id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission)
               VALUES ('fictional-workspace','fictional-project','fictional-machine',1,'fixture-workspace',
                       decode(repeat('01',32),'hex'),'fixture-scope','read');
             INSERT INTO checklist.project_grants (project_id,issuer_id,generation,workspace_id,capabilities)
               VALUES ('fictional-project','fictional-worker',2,'fictional-workspace','{}');
             UPDATE checklist.sessions SET principal='fictional-worker',machine_id='fictional-machine',
               authorization_generation=2,state='active' WHERE id='fictional-worker';
             UPDATE checklist.session_projects SET generation=2,status='active',workspace_id='fictional-workspace'
               WHERE session_id='fictional-worker';
             INSERT INTO checklist.identity_broker_sessions (session_id,machine_generation,workspace_id,
               workspace_revision,machine_grant_generation,attestation)
               VALUES ('fictional-worker',1,'fictional-workspace',1,1,
                 jsonb_build_object('root_ref','fixture-workspace','root_fingerprint',repeat('01',32),
                                    'binding_scope','fixture-scope'))",
        ).execute(&self.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.identity_token_families(id,issuer_id,incarnation,authority_epoch)
             VALUES ($1,'fictional-worker',$2,1)",
        ).bind(Uuid::new_v4()).bind(self.destination.incarnation)
            .execute(&self.pool).await.unwrap();
        let value = serde_json::to_vec(&["fictional-install", "fictional-conversation"]).unwrap();
        sqlx::query(
            "INSERT INTO checklist.native_conversations (issuer_lineage_id,provider,native_conversation_id,session_id)
             VALUES ('fictional-machine','codex',$1,'fictional-worker')",
        ).bind(checklist_store_records::importer::hex(&digest(&value))).execute(&self.pool).await.unwrap();
    }

    pub(super) async fn seed_worker_machine_grant(&self) {
        sqlx::query(
            "INSERT INTO checklist.project_grants (project_id,issuer_id,generation,workspace_id,capabilities)
             VALUES ('fictional-project','fictional-machine',1,'fictional-workspace','{}')",
        ).execute(&self.pool).await.unwrap();
    }

    pub(super) fn restore_statement(&self) -> RestoreVerification {
        RestoreVerification {
            server: self.destination.server,
            source_incarnation: self.destination.incarnation,
            destination_incarnation: Uuid::new_v4(),
            destination_build: self.destination.build,
            backup_generation: "synthetic-backup".into(),
            backup_manifest_digest: digest(b"fixture backup manifest"),
            database_dump_digest: digest(b"fixture verified PostgreSQL dump"),
            object_graph_digest: digest(b"fixture verified object graph"),
            expires_at: self.expiry.clone(),
            discrepancies: 0,
        }
    }

    pub(super) async fn fence_for_restore(&self) {
        Store::for_verified_primary(
            self.pool.clone(),
            Identity {
                server_id: self.destination.server,
                incarnation: self.destination.incarnation,
            },
            AdmissionKey::generate().unwrap(),
        )
        .fence()
        .await
        .unwrap();
    }

    pub(super) async fn restore(
        &self,
        verifier: &Key,
        proof: &Signed<RestoreVerification>,
    ) -> checklist_store_records::importer::Result<Identity> {
        fence_restored_application(&self.pool, verifier.public(), proof).await
    }

    pub(super) fn owner_link(&self, _: &Synthetic, snapshot: Digest, legacy: &str) -> IdentityLink {
        IdentityLink {
            destination: self.destination,
            source_snapshot: snapshot,
            source_incarnation: SOURCE.parse().unwrap(),
            legacy_principal: legacy.into(),
            verified_principal: "fictional-owner".into(),
            expires_at: self.expiry.clone(),
            issuer: LinkIssuer::Owner {
                device: "fictional-owner-device".into(),
                generation: 1,
            },
        }
    }

    pub(super) fn worker_link(&self, _: &Synthetic, snapshot: Digest) -> IdentityLink {
        IdentityLink {
            destination: self.destination,
            source_snapshot: snapshot,
            source_incarnation: SOURCE.parse().unwrap(),
            legacy_principal: WORKER.into(),
            verified_principal: WORKER.into(),
            expires_at: self.expiry.clone(),
            issuer: LinkIssuer::Worker(WorkerLineage {
                machine: "fictional-machine".into(),
                machine_generation: 1,
                project: PROJECT.into(),
                workspace: "fictional-workspace".into(),
                session: WORKER.into(),
                prior_authorization_generation: 1,
                authorization_generation: 2,
                provider: "codex".into(),
                native_installation: "fictional-install".into(),
                conversation: "fictional-conversation".into(),
                subagent: None,
                project_grant_generation: 2,
            }),
        }
    }

    pub(super) fn verification(
        &self,
        fixture: &Synthetic,
        snapshot: Digest,
        projected: Digest,
    ) -> IndependentVerification {
        IndependentVerification {
            destination: self.destination,
            source_snapshot: snapshot,
            source_incarnation: SOURCE.parse().unwrap(),
            source_fence: FENCE.parse().unwrap(),
            source_fence_digest: file_digest(&fixture.fence),
            manifest_digest: fixture.manifest,
            projected_digest: projected,
            target_graph_digest: digest(b"synthetic independent comparison"),
            discrepancies: 0,
        }
    }

    pub(super) fn approval(&self, receipt: &Signed<IndependentVerification>) -> CutoverApproval {
        CutoverApproval {
            verification_digest: receipt.evidence_digest().unwrap(),
            destination: self.destination,
            owner_device: "fictional-owner-device".into(),
            owner_generation: 1,
            expires_at: self.expiry.clone(),
        }
    }
}

fn selection_of(fence: &Path) -> serde_json::Value {
    let fence: serde_json::Value = serde_json::from_slice(&fs::read(fence).unwrap()).unwrap();
    serde_json::json!({
        "format": "checklist-archive-selection",
        "version": 1,
        "selection_id": fence["fence_id"],
        "source_incarnation": fence["source_incarnation"],
        "source_manifest_sha256": fence["source_manifest_sha256"],
        "captured_at": fence["captured_at"],
    })
}
