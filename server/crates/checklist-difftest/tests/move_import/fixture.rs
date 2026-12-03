use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::{Identity, InitialMode};
use checklist_store_records::importer::{
    ApprovedBundle, CaptureProof, CutoverApproval, Destination, Digest, IdentityLink,
    ImportStorage, Importer, IndependentVerification, LinkIssuer, RestoreVerification, Signed,
    WorkerLineage, digest, fence_restored_application,
};
use checklist_store_runtime::Store;
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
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
        let garage = std::env::var("CHECKLIST_TEST_S3_ADDR").expect("disposable Garage");
        let access =
            std::env::var("CHECKLIST_7AB_S3_ACCESS").expect("synthetic Garage test access");
        let secret =
            std::env::var("CHECKLIST_7AB_S3_SECRET").expect("synthetic Garage test secret");
        let bucket =
            std::env::var("CHECKLIST_7AB_S3_BUCKET").expect("disposable Garage test bucket");
        let s3 = ImportStorage::connect(
            &format!("http://{garage}"),
            "us-east-1",
            &access,
            &secret,
            None,
            &bucket,
        )
        .unwrap();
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
        Store::migrate(&pool).await.unwrap();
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
    pub(super) fn exported(services: &Services) -> Self {
        let root = services
            .scratch
            .join(format!("7Ab-export-{}", Uuid::new_v4()));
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
        let fence = root.join("fence.json");
        let bundle = root.join("output");
        let result = Command::new(exporter_binary())
            .args(["move", "export", "--capture"])
            .arg(root.join("capture"))
            .arg("--fence")
            .arg(&fence)
            .arg("--fence-sha256")
            .arg(String::from_utf8(result.stdout).unwrap().trim())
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
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/7Ab/make_projection.py");
        let result = Command::new("python3")
            .arg(fixture)
            .arg(&root)
            .arg(case)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "sealed fixture creation failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        if case.starts_with("exportable") {
            let fence = root.join("fence.json");
            let bundle = root.join("output");
            let result = Command::new(exporter_binary())
                .args(["move", "export", "--capture"])
                .arg(root.join("capture"))
                .arg("--fence")
                .arg(&fence)
                .arg("--fence-sha256")
                .arg(checklist_store_records::importer::hex(&file_digest(&fence)))
                .arg("--output")
                .arg(&bundle)
                .args(["--exporter-build", "7Ab-exportable-fixture"])
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "typed synthetic export failed: {}",
                String::from_utf8_lossy(&result.stderr)
            );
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
}

fn exporter_binary() -> PathBuf {
    std::env::var_os("CHECKLIST_5B_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("checklist")
        })
}

pub(super) fn file_digest(path: &Path) -> Digest {
    digest(&fs::read(path).unwrap())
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

async fn seed_issuer(
    pool: &PgPool,
    device: &str,
    principal: &str,
    kind: &str,
    key: &Key,
    purpose: &str,
) {
    sqlx::query(
        "WITH saved AS (INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
         VALUES ($1,$2,$3,$4,clock_timestamp()) RETURNING id)
         INSERT INTO checklist.issuer_keys (issuer_id,generation,purpose,public_key,fingerprint)
         SELECT id,$4,$5,$6,$7 FROM saved",
    ).bind(device).bind(principal).bind(kind).bind(1_i64).bind(purpose)
        .bind(key.public()).bind(&digest(key.public())[..]).execute(pool).await.unwrap();
}

pub(super) struct Key(EcdsaKeyPair);

impl Key {
    pub(super) fn new() -> Self {
        let random = SystemRandom::new();
        let bytes =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random).unwrap();
        Self(
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, bytes.as_ref(), &random)
                .unwrap(),
        )
    }

    pub(super) fn public(&self) -> &[u8] {
        self.0.public_key().as_ref()
    }

    // A Value bound selects the Serialize implementation without a direct
    // serde dependency in this gate's manifest.
    pub(super) fn signature<T>(&self, purpose: &str, value: &T) -> Vec<u8>
    where
        for<'a> serde_json::Value: From<Proof<'a, T>>,
    {
        let body = serde_json::Value::from(Proof(value));
        let bytes = Signed::message(purpose, &body).unwrap();
        self.0
            .sign(&SystemRandom::new(), &bytes)
            .unwrap()
            .as_ref()
            .to_vec()
    }

    pub(super) fn signed<T>(&self, purpose: &str, statement: T) -> Signed<T>
    where
        for<'a> serde_json::Value: From<Proof<'a, T>>,
    {
        let signature = self.signature(purpose, &statement);
        Signed {
            statement,
            signature,
        }
    }
}

pub struct Proof<'a, T>(&'a T);

impl From<Proof<'_, IdentityLink>> for serde_json::Value {
    fn from(proof: Proof<'_, IdentityLink>) -> Self {
        serde_json::to_value(proof.0).unwrap()
    }
}

impl From<Proof<'_, IndependentVerification>> for serde_json::Value {
    fn from(proof: Proof<'_, IndependentVerification>) -> Self {
        serde_json::to_value(proof.0).unwrap()
    }
}

impl From<Proof<'_, CutoverApproval>> for serde_json::Value {
    fn from(proof: Proof<'_, CutoverApproval>) -> Self {
        serde_json::to_value(proof.0).unwrap()
    }
}

impl From<Proof<'_, RestoreVerification>> for serde_json::Value {
    fn from(proof: Proof<'_, RestoreVerification>) -> Self {
        serde_json::to_value(proof.0).unwrap()
    }
}
