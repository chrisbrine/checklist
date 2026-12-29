use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, EnrollmentPurpose, EnrollmentTarget, Envelope, KeyPurpose,
    MachineApproval, Origin, Permission, PublicKey, Signature, encode_secret,
};
use checklist_store_admission::{Admission, proof::AdmissionKey};
use checklist_store_core::{Identity, InitialMode};
use checklist_store_identity::{
    ApprovedEnrollment, Credentials, OperatorAuthority, PairFinish, PairStart, owner::OwnerHeaders,
};
use checklist_store_runtime::{
    Store,
    identity::{IdentityService, Mutation, fixture::credentials},
};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING as SIGN_ALG, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgQueryResult};
use sqlx::{Connection, Error, PgConnection, PgPool};
use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::{
    Arc, Mutex, OnceLock, PoisonError,
    atomic::{AtomicUsize, Ordering},
};
use std::{env, process, str::FromStr, time::Duration};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};
use uuid::Uuid;

#[path = "approval.rs"]
mod approval;
pub use approval::{add_other_project_workspace, approve_bound_workspace, machine_approval};

pub const OWNER_ID: &str = "owner-device";
pub const OWNER_PRINCIPAL: &str = "fixture-owner";
pub const RECOVERY_TEST_KEY: &[u8; 32] = &[42; 32];
pub const PROJECT: &str = "project-identity";
pub const OTHER_PROJECT: &str = "other-project";
pub const MACHINE_ID: &str = "machine-fixture";

type TemplateSlot = (OnceCell<String>, AsyncMutex<()>);

pub struct Fixture {
    pub pool: PgPool,
    pub store: Arc<Store>,
    pub service: Arc<IdentityService>,
    pub operator: OperatorAuthority,
    pub owner_key: Key,
    pub recovery_key: Key,
    pub owner: Credentials,
    checkouts: Arc<AtomicUsize>,
}

impl Fixture {
    pub async fn new() -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let endpoint = disposable_endpoint();
        let database = clone_migrated_database(&endpoint).await;
        let (pool, checkouts) = counted_pool(endpoint.database(&database)).await;
        let identity = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        Store::initialize(&pool, identity, InitialMode::Writable)
            .await
            .unwrap();
        let fixture = Self::with_owner(pool, identity, checkouts).await;
        seed_owner_scope(&fixture.pool).await;
        fixture
    }

    pub async fn with_owner(pool: PgPool, identity: Identity, checkouts: Arc<AtomicUsize>) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let store = fixture_store(pool.clone(), identity);
        let (service, operator) = identity_service(store.clone());
        let (owner_key, recovery_key) = (Key::new(), Key::new());
        let target = owner_key.target(OWNER_ID, KeyPurpose::OwnerSigning);
        let approved = credentials(&service)
            .approve_first_owner(&operator, OWNER_PRINCIPAL, recovery_key.public(), target)
            .await
            .expect("restricted first owner approval");
        let owner = pair(&service, Audience::Owner, &approved, &owner_key).await;
        let service = Arc::new(service);
        Self {
            pool,
            store,
            service,
            operator,
            owner_key,
            recovery_key,
            owner,
            checkouts,
        }
    }

    pub fn checkouts(&self) -> usize {
        self.checkouts.load(Ordering::Relaxed)
    }

    pub async fn machine_approval(&self, id: &str, k: &Key, p: Permission) -> ApprovedEnrollment {
        let target = k.target(id, KeyPurpose::MachineAttestation);
        self.approve_machine(target, machine_approval(p)).await
    }

    pub async fn machine(&self, permission: Permission) -> (Key, Credentials) {
        let k = Key::new();
        let a = self.machine_approval(MACHINE_ID, &k, permission).await;
        let c = pair(&self.service, Audience::Machine, &a, &k).await;
        (k, c)
    }

    pub async fn enroll_approved_machine(
        &self,
        id: &str,
        k: &Key,
        a: MachineApproval,
    ) -> Credentials {
        let target = k.target(id, KeyPurpose::MachineAttestation);
        self.enroll_machine_target(k, target, a).await
    }

    pub async fn enroll_machine_target(
        &self,
        key: &Key,
        target: EnrollmentTarget,
        approval: MachineApproval,
    ) -> Credentials {
        let approved = self.approve_machine(target, approval).await;
        pair(&self.service, Audience::Machine, &approved, key).await
    }

    async fn approve_machine(&self, t: EnrollmentTarget, a: MachineApproval) -> ApprovedEnrollment {
        let purpose = EnrollmentPurpose::MachineEnroll;
        let args = json!({"purpose": purpose, "target": t, "machine": a});
        let signed = sign_command(self, "POST /v1/auth/machines/enrollments", None, &args).await;
        let tok = &self.owner.access_token;
        let res = self
            .service
            .approve_enrollment(tok, signed.mutation(), t, Some(a), purpose)
            .await;
        res.expect("signed machine approval")
            .1
            .expect("fresh enrollment code")
    }
}

pub fn disposable_endpoint() -> PgConnectOptions {
    let test_dsn = env::var_os("CHECKLIST_TEST_DATABASE_URL").unwrap_or_else(|| {
        // Every case in identity and owner_slice opens this fixture. End the
        // gate once, before connecting, including under parallel libtest.
        static SKIP: std::sync::Once = std::sync::Once::new();
        SKIP.call_once(|| {
            let gate = module_path!().split("::").next().expect("gate name");
            // Write directly to the stream to bypass libtest's capture.
            let mut err = io::stderr();
            let _ = writeln!(err, "{gate} skipped: CHECKLIST_TEST_DATABASE_URL unset");
            process::exit(0);
        });
        unreachable!();
    });
    let ep = PgConnectOptions::from_str(test_dsn.to_str().expect("UTF-8 URL")).expect("db URL");
    assert_eq!(ep.get_host(), "127.0.0.1", "disposable loopback only");
    ep
}

async fn connect_control(endpoint: &PgConnectOptions) -> PgConnection {
    let mut c = PgConnection::connect_with(endpoint).await.unwrap();
    let v: String = sqlx::query_scalar("SHOW server_version_num")
        .fetch_one(&mut c)
        .await
        .unwrap();
    assert!((190_000..200_000).contains(&v.parse::<u32>().expect("numeric server version")));
    c
}

async fn exec_ddl(c: &mut PgConnection, sql: String) -> sqlx::Result<PgQueryResult> {
    sqlx::query(sqlx::AssertSqlSafe(sql)).execute(c).await
}

pub async fn create_disposable_database(endpoint: &PgConnectOptions) -> String {
    let mut control = connect_control(endpoint).await;
    let db = format!("identity_{}", Uuid::new_v4().simple());
    // Both the prefix and the UUID hexadecimal suffix are generated here.
    exec_ddl(&mut control, format!("CREATE DATABASE {db}"))
        .await
        .unwrap();
    let _ = control.close().await;
    db
}

async fn clone_migrated_database(ep: &PgConnectOptions) -> String {
    static TPLS: OnceLock<Mutex<HashMap<String, Arc<TemplateSlot>>>> = OnceLock::new();
    let (h, p, u, d) = (
        ep.get_host(),
        ep.get_port(),
        ep.get_username(),
        ep.get_database().unwrap_or_default(),
    );
    let slot = TPLS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(format!("{h}:{p}:{u}:{d}"))
        .or_insert_with(|| Arc::new((OnceCell::new(), AsyncMutex::new(()))))
        .clone();
    let tpl = slot.0.get_or_init(|| build_template(ep)).await;
    let _guard = slot.1.lock().await;
    let mut c = PgConnection::connect_with(ep).await.unwrap();
    let db = format!("identity_{}", Uuid::new_v4().simple());
    // Prefix, UUID hex suffix, and process template name are generated here.
    let sql = format!("CREATE DATABASE {db} TEMPLATE {tpl}");
    for attempt in 0..20 {
        let Err(err) = exec_ddl(&mut c, sql.clone()).await else {
            let _ = c.close().await;
            return db;
        };
        let busy = matches!(&err, Error::Database(d) if d.code().as_deref() == Some("55006"));
        assert!(busy && attempt + 1 < 20, "clone from {tpl}: {err}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("exhausted template clone retries for {tpl}");
}

async fn build_template(ep: &PgConnectOptions) -> String {
    let mut c = connect_control(ep).await;
    let tpl = format!("identity_tpl_{}_{}", process::id(), Uuid::new_v4().simple());
    // Prefix, process ID, and UUID hex suffix are generated here.
    exec_ddl(&mut c, format!("CREATE DATABASE {tpl}"))
        .await
        .unwrap();
    let opts = PgPoolOptions::new().max_connections(1);
    let pool = opts.connect_with(ep.clone().database(&tpl)).await.unwrap();
    Store::migrate(&pool, checklist_store_migrations::migrator())
        .await
        .expect("identity migrations");
    pool.close().await;
    let sql = "SELECT count(*) FROM pg_stat_activity WHERE datname = $1";
    for _ in 0..200 {
        let q = sqlx::query_scalar::<_, i64>(sql).bind(&tpl);
        if q.fetch_one(&mut c).await.unwrap() == 0 {
            let _ = c.close().await;
            return tpl;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("template database {tpl} still has active sessions");
}

pub async fn counted_pool(endpoint: PgConnectOptions) -> (PgPool, Arc<AtomicUsize>) {
    let checkouts = Arc::new(AtomicUsize::new(0));
    let (new_conn, reused_conn) = (checkouts.clone(), checkouts.clone());
    let pool = PgPoolOptions::new()
        .max_connections(12)
        .after_connect(move |_, _| {
            new_conn.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(()) })
        })
        .before_acquire(move |_, _| {
            reused_conn.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(true) })
        })
        .connect_with(endpoint)
        .await
        .expect("synthetic database connection");
    (pool, checkouts)
}

async fn seed_owner_scope(pool: &PgPool) {
    let project = "INSERT INTO checklist.projects (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number) VALUES ($1,1,$1,'ID','owner_only',1,1,1,1,30,1,1,1)";
    let fence = "INSERT INTO checklist.project_removal_fences (project_id) VALUES ($1)";
    let req = "INSERT INTO checklist.human_requests (project_id,id,revision,requester_kind,requester_label,form_revision,blocking,state,created_at,updated_at,form) VALUES ($1,'request',1,'system','fixture',1,true,'open',clock_timestamp(),clock_timestamp(),'{}')";
    for id in [PROJECT, OTHER_PROJECT] {
        for sql in [project, fence] {
            let q = sqlx::query(sql).bind(id);
            q.execute(pool).await.unwrap();
        }
        grant_owner_project(pool, id).await;
    }
    let q = sqlx::query(req).bind(PROJECT);
    q.execute(pool).await.unwrap();
}

pub async fn grant_owner_project(pool: &PgPool, id: &str) {
    let sql = "INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities) VALUES ($1,$2,1,'[]')";
    let q = sqlx::query(sql).bind(id).bind(OWNER_ID);
    q.execute(pool).await.unwrap();
}

pub fn service(pool: &PgPool, identity: Identity) -> (IdentityService, OperatorAuthority) {
    identity_service(fixture_store(pool.clone(), identity))
}

fn fixture_store(pool: PgPool, identity: Identity) -> Arc<Store> {
    let key = AdmissionKey::new(&[53; 32]);
    Arc::new(Store::for_verified_primary(pool, identity, key))
}

fn identity_service(store: Arc<Store>) -> (IdentityService, OperatorAuthority) {
    let origin = Origin::parse("https://identity.example").expect("fixture origin");
    IdentityService::new(store, origin, RECOVERY_TEST_KEY, 1).expect("fixture identity service")
}

pub struct Key(EcdsaKeyPair);

impl Default for Key {
    fn default() -> Self {
        Self::new()
    }
}

impl Key {
    pub fn new() -> Self {
        let doc = EcdsaKeyPair::generate_pkcs8(&SIGN_ALG, &SystemRandom::new()).expect("test key");
        Self::from_pkcs8(doc.as_ref())
    }

    pub fn from_pkcs8(bytes: &[u8]) -> Self {
        Self(
            EcdsaKeyPair::from_pkcs8(&SIGN_ALG, bytes, &SystemRandom::new()).expect("test keypair"),
        )
    }

    pub fn public(&self) -> PublicKey {
        PublicKey::from_sec1(self.0.public_key().as_ref()).expect("uncompressed software P-256 key")
    }

    pub fn target(&self, issuer: &str, purpose: KeyPurpose) -> EnrollmentTarget {
        let fingerprint = self.public().fingerprint();
        EnrollmentTarget {
            issuer_id: issuer.to_owned(),
            fingerprint,
            generation: None,
            purpose,
        }
    }

    pub fn sign(&self, envelope: &Envelope) -> Signature {
        Signature::parse(&self.wire_signature(envelope)).expect("test signature format")
    }

    pub fn wire_signature(&self, envelope: &Envelope) -> String {
        self.sign_bytes(&envelope.message().expect("canonical message"))
    }

    pub fn sign_bytes(&self, bytes: &[u8]) -> String {
        let sig = self.0.sign(&SystemRandom::new(), bytes).unwrap();
        encode_secret(sig.as_ref())
    }
}

pub fn pair_start(approved: &ApprovedEnrollment, key: &Key) -> PairStart {
    PairStart {
        approval_id: approved.approval_id,
        code: approved.code.clone(),
        public_key: key.public(),
    }
}

pub fn pair_finish(approved: &ApprovedEnrollment, key: &Key, envelope: &Envelope) -> PairFinish {
    PairFinish {
        approval_id: approved.approval_id,
        code: approved.code.clone(),
        public_key: key.public(),
        challenge_id: envelope.challenge_id,
        command_id: envelope.command_id,
        signature: key.sign(envelope),
    }
}

pub async fn pair(
    s: &IdentityService,
    a: Audience,
    p: &ApprovedEnrollment,
    k: &Key,
) -> Credentials {
    let start = pair_start(p, k);
    let mut e = s.pair_challenge(a, start).await.unwrap().envelope;
    e.command_id = Uuid::new_v4();
    s.finish_pair(a, pair_finish(p, k, &e)).await.unwrap()
}

pub struct Signed {
    admission: Admission,
    command_id: String,
    pub headers: OwnerHeaders,
}

impl Signed {
    pub fn mutation(&self) -> Mutation<'_> {
        Mutation {
            command_id: &self.command_id,
            admission: Some(self.admission.proof()),
            signature: Some(&self.headers),
        }
    }
}

pub async fn sign_command(f: &Fixture, m: &str, p: Option<&str>, a: &Value) -> Signed {
    sign_command_as(&f.service, &f.owner, &f.owner_key, m, p, a).await
}

pub async fn sign_command_as(
    service: &IdentityService,
    owner: &Credentials,
    key: &Key,
    method: &str,
    project: Option<&str>,
    args: &Value,
) -> Signed {
    let tok = &owner.access_token;
    let adm = service.mint(tok, Audience::Owner).await.unwrap();
    let digest = command_digest(method, project, args);
    let cid = adm.command_id.as_uuid();
    let challenge = service.owner_challenge(tok, method, project, cid, digest);
    let env = challenge.await.unwrap().envelope;
    let headers = OwnerHeaders {
        device_id: owner.issuer_id.clone(),
        challenge_id: env.challenge_id,
        signature: key.sign(&env),
    };
    Signed {
        command_id: adm.command_id.to_string(),
        admission: adm,
        headers,
    }
}

pub fn command_digest(method: &str, project: Option<&str>, args: &Value) -> Digest {
    Digest::canonical(&json!({"method":method,"project_id":project,"args":args}))
        .expect("logical fixture digest")
}

pub fn native_binding() -> BrokerBinding {
    BrokerBinding {
        provider: "codex".to_owned(),
        native_installation: "supervised-provider".to_owned(),
        conversation: "conversation-1".to_owned(),
        subagent: None,
        parent_session: None,
        workspace_id: "approved-root".to_owned(),
        root_ref: "fixture-root-ref".to_owned(),
        root_fingerprint: Digest::hash(b"approved-root"),
        binding_scope: "fixture-namespace".to_owned(),
        roles: ["worker", "orchestrator"].map(str::to_owned).into(),
        capabilities: ["settings_read", "settings_write", "human_request_answer"]
            .map(str::to_owned)
            .into(),
    }
}
