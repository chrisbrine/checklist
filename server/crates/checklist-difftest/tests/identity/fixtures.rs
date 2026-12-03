use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, EnrollmentPurpose, EnrollmentTarget, Envelope, KeyPurpose,
    MachineApproval, Permission, PublicKey, Signature, WorkspaceApproval, encode_secret,
};
use checklist_store::{
    Error, Store,
    admission::{
        Admission, AdmissionKey, CommandOutcome, ReceiptBody, RemovalScope, Terminal,
        TransactionWork,
    },
    base::{Identity, InitialMode},
    identity::{
        AgentEnroll, ApprovedEnrollment, Credentials, IdentityService, Mutation, OperatorAuthority,
        OwnerCommand, OwnerHeaders, PairFinish, PairStart,
    },
};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgConnectOptions};
use std::{
    env,
    io::{self, Write},
    process,
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use uuid::Uuid;

pub const OWNER_ID: &str = "owner-device";
pub const OWNER_PRINCIPAL: &str = "fixture-owner";
pub const RECOVERY_TEST_KEY: &[u8; 32] = &[42; 32];
pub const PROJECT: &str = "project-identity";
pub const OTHER_PROJECT: &str = "other-project";
pub const MACHINE_ID: &str = "machine-fixture";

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
        let endpoint = disposable_endpoint();
        let database = create_disposable_database(&endpoint).await;
        let (pool, checkouts) = counted_pool(endpoint.database(&database)).await;
        Store::migrate(&pool).await.expect("identity migrations");
        let identity = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        Store::initialize(&pool, identity, InitialMode::Writable)
            .await
            .expect("initialize the fixture");
        let store = Arc::new(Store::for_verified_primary(
            pool.clone(),
            identity,
            AdmissionKey::new(&[53; 32]),
        ));
        let (service, operator) = identity_service(store.clone());
        let owner_key = Key::new();
        let recovery_key = Key::new();
        let approved = service
            .approve_first_owner(
                &operator,
                OWNER_PRINCIPAL,
                recovery_key.public(),
                owner_key.target(OWNER_ID, KeyPurpose::OwnerSigning),
            )
            .await
            .expect("restricted first owner approval");
        let owner = pair(&service, Audience::Owner, &approved, &owner_key).await;
        seed_owner_scope(&pool).await;
        Self {
            pool,
            store,
            service: Arc::new(service),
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

    pub async fn machine_approval(
        &self,
        id: &str,
        key: &Key,
        permission: Permission,
    ) -> ApprovedEnrollment {
        let target = key.target(id, KeyPurpose::MachineAttestation);
        self.approve_machine(target, machine_approval(permission))
            .await
    }

    pub async fn machine(&self, permission: Permission) -> (Key, Credentials) {
        let key = Key::new();
        let approved = self.machine_approval(MACHINE_ID, &key, permission).await;
        let credentials = pair(&self.service, Audience::Machine, &approved, &key).await;
        (key, credentials)
    }

    pub async fn enroll_approved_machine(
        &self,
        id: &str,
        key: &Key,
        approval: MachineApproval,
    ) -> Credentials {
        let target = key.target(id, KeyPurpose::MachineAttestation);
        self.enroll_machine_target(key, target, approval).await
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

    async fn approve_machine(
        &self,
        target: EnrollmentTarget,
        approval: MachineApproval,
    ) -> ApprovedEnrollment {
        let purpose = EnrollmentPurpose::MachineEnroll;
        let signed = sign_command(
            self,
            "POST /v1/auth/machines/enrollments",
            None,
            &json!({"purpose":purpose,"target":target,"machine":approval}),
        )
        .await;
        self.service
            .approve_enrollment(
                &self.owner.access_token,
                signed.mutation(),
                target,
                Some(approval),
                purpose,
            )
            .await
            .expect("signed machine approval")
            .1
            .expect("fresh enrollment code")
    }

    pub async fn agent(
        &self,
        machine_key: &Key,
        machine: &Credentials,
        binding: &BrokerBinding,
    ) -> Credentials {
        let challenge = self
            .service
            .agent_challenge(&machine.access_token, binding)
            .await
            .expect("attestation challenge");
        let mut envelope = challenge.envelope;
        envelope.command_id = Uuid::new_v4();
        self.service
            .enroll_agent(
                &machine.access_token,
                AgentEnroll {
                    challenge_id: envelope.challenge_id,
                    command_id: envelope.command_id,
                    binding: binding.clone(),
                    signature: machine_key.sign(&envelope),
                },
            )
            .await
            .expect("attested agent enrollment")
    }

    pub async fn count_owner_proofs(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.owner_proofs")
            .fetch_one(&self.pool)
            .await
            .expect("proof count")
    }

    pub async fn count_responses(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM checklist.request_responses WHERE origin='owner_verified'",
        )
        .fetch_one(&self.pool)
        .await
        .expect("response count")
    }
}

fn disposable_endpoint() -> PgConnectOptions {
    let test_dsn = env::var_os("CHECKLIST_TEST_DATABASE_URL").unwrap_or_else(|| {
        // Every case in identity and owner_slice opens this fixture. End the
        // gate once, before connecting, including under parallel libtest.
        static SKIP: std::sync::Once = std::sync::Once::new();
        SKIP.call_once(|| {
            let gate = module_path!().split("::").next().expect("gate name");
            // Write directly to the stream to bypass libtest's capture.
            let _ = writeln!(
                io::stderr(),
                "{gate} skipped: CHECKLIST_TEST_DATABASE_URL unset"
            );
            process::exit(0);
        });
        unreachable!();
    });
    let test_dsn = test_dsn
        .into_string()
        .expect("fixture database URL must be UTF-8");
    let endpoint = PgConnectOptions::from_str(&test_dsn).expect("fixture database URL");
    assert_eq!(
        endpoint.get_host(),
        "127.0.0.1",
        "use the disposable loopback tunnel"
    );
    endpoint
}

async fn create_disposable_database(endpoint: &PgConnectOptions) -> String {
    let control = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(endpoint.clone())
        .await
        .expect("disposable database connection");
    let version: String = sqlx::query_scalar("SHOW server_version_num")
        .fetch_one(&control)
        .await
        .expect("PostgreSQL version");
    assert!((190000..200000).contains(&version.parse::<u32>().expect("numeric server version")));
    let database = format!("identity_{}", Uuid::new_v4().simple());
    // Both the prefix and the UUID hexadecimal suffix are generated here.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}")))
        .execute(&control)
        .await
        .expect("create synthetic database");
    control.close().await;
    database
}

async fn counted_pool(endpoint: PgConnectOptions) -> (PgPool, Arc<AtomicUsize>) {
    let checkouts = Arc::new(AtomicUsize::new(0));
    let new_connections = checkouts.clone();
    let reused_connections = checkouts.clone();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(12)
        .after_connect(move |_, _| {
            new_connections.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(()) })
        })
        .before_acquire(move |_, _| {
            reused_connections.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(true) })
        })
        .connect_with(endpoint)
        .await
        .expect("synthetic database connection");
    (pool, checkouts)
}

async fn seed_owner_scope(pool: &PgPool) {
    for id in [PROJECT, OTHER_PROJECT] {
        sqlx::query(
            "INSERT INTO checklist.projects
             (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,
              context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
             VALUES ($1,1,$1,'ID','owner_only',1,1,1,1,30,1,1,1)"
        ).bind(id).execute(pool).await.expect("synthetic project");
        sqlx::query("INSERT INTO checklist.project_removal_fences (project_id) VALUES ($1)")
            .bind(id)
            .execute(pool)
            .await
            .expect("synthetic removal fence");
        sqlx::query(
            "INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities)
             VALUES ($1,$2,1,'[]')",
        )
        .bind(id)
        .bind(OWNER_ID)
        .execute(pool)
        .await
        .expect("fixture owner scope");
    }
    sqlx::query(
        "INSERT INTO checklist.human_requests
         (project_id,id,revision,requester_kind,requester_label,form_revision,blocking,state,created_at,updated_at,form)
         VALUES ($1,'request',1,'system','fixture',1,true,'open',clock_timestamp(),clock_timestamp(),'{}')",
    ).bind(PROJECT).execute(pool).await.expect("synthetic human request");
}

pub fn service(pool: &PgPool, identity: Identity) -> (IdentityService, OperatorAuthority) {
    identity_service(Arc::new(Store::for_verified_primary(
        pool.clone(),
        identity,
        AdmissionKey::new(&[53; 32]),
    )))
}

fn identity_service(store: Arc<Store>) -> (IdentityService, OperatorAuthority) {
    IdentityService::new(
        store,
        checklist_domain::identity::Origin::parse("https://identity.example")
            .expect("fixture origin"),
        RECOVERY_TEST_KEY,
        1,
    )
    .expect("fixture identity service")
}

pub struct Key(EcdsaKeyPair);

impl Default for Key {
    fn default() -> Self {
        Self::new()
    }
}

impl Key {
    pub fn new() -> Self {
        let rng = SystemRandom::new();
        let document =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).expect("test key");
        Self::from_pkcs8(document.as_ref())
    }

    pub fn from_pkcs8(bytes: &[u8]) -> Self {
        Self(
            EcdsaKeyPair::from_pkcs8(
                &ECDSA_P256_SHA256_FIXED_SIGNING,
                bytes,
                &SystemRandom::new(),
            )
            .expect("test keypair"),
        )
    }

    pub fn public(&self) -> PublicKey {
        PublicKey::from_sec1(self.0.public_key().as_ref()).expect("uncompressed software P-256 key")
    }

    pub fn target(&self, issuer: &str, purpose: KeyPurpose) -> EnrollmentTarget {
        EnrollmentTarget {
            issuer_id: issuer.to_owned(),
            fingerprint: self.public().fingerprint(),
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

    fn sign_bytes(&self, bytes: &[u8]) -> String {
        encode_secret(
            self.0
                .sign(&SystemRandom::new(), bytes)
                .expect("synthetic key signature")
                .as_ref(),
        )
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
    service: &IdentityService,
    audience: Audience,
    approval: &ApprovedEnrollment,
    key: &Key,
) -> Credentials {
    let mut envelope = service
        .pair_challenge(audience, pair_start(approval, key))
        .await
        .expect("pair challenge")
        .envelope;
    envelope.command_id = Uuid::new_v4();
    service
        .finish_pair(audience, pair_finish(approval, key, &envelope))
        .await
        .expect("proof of approved pairing key")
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

    pub fn command<'a>(
        &'a self,
        method: &'a str,
        project: Option<&'a str>,
        args: &'a Value,
    ) -> OwnerCommand<'a> {
        OwnerCommand {
            method,
            project,
            command_id: &self.command_id,
            admission: Some(self.admission.proof()),
            signature: Some(&self.headers),
            args,
            legacy_digest: None,
            removes_content: false,
            removal_scope: if project.is_some() {
                RemovalScope::Project
            } else {
                RemovalScope::Store
            },
        }
    }
}

pub async fn sign_command(
    fixture: &Fixture,
    method: &str,
    project: Option<&str>,
    args: &Value,
) -> Signed {
    sign_command_as(
        &fixture.service,
        &fixture.owner,
        &fixture.owner_key,
        method,
        project,
        args,
    )
    .await
}

pub async fn sign_command_as(
    service: &IdentityService,
    owner: &Credentials,
    key: &Key,
    method: &str,
    project: Option<&str>,
    args: &Value,
) -> Signed {
    let admission = service
        .mint(&owner.access_token, Audience::Owner)
        .await
        .expect("mint admission");
    let digest = command_digest(method, project, args);
    let envelope = service
        .owner_challenge(
            &owner.access_token,
            method,
            project,
            admission.command_id.as_uuid(),
            digest,
        )
        .await
        .expect("fresh signed-command challenge")
        .envelope;
    let headers = OwnerHeaders {
        device_id: owner.issuer_id.clone(),
        challenge_id: envelope.challenge_id,
        signature: key.sign(&envelope),
    };
    Signed {
        command_id: admission.command_id.to_string(),
        admission,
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
        roles: ["worker", "orchestrator"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        capabilities: ["settings_read", "settings_write", "human_request_answer"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
    }
}

pub fn machine_approval(permission: Permission) -> MachineApproval {
    let binding = native_binding();
    MachineApproval {
        providers: ["codex".to_owned()].into(),
        workspaces: vec![WorkspaceApproval {
            id: binding.workspace_id,
            project_id: PROJECT.to_owned(),
            root_ref: binding.root_ref,
            root_fingerprint: binding.root_fingerprint,
            binding_scope: binding.binding_scope,
            permission,
            capabilities: ["settings_read".to_owned(), "settings_write".to_owned()].into(),
        }],
    }
}

pub fn terminal() -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(json!({"ok":true})),
    )))
}

pub fn error_code<T>(result: Result<T, impl Into<Error>>, expected: &str) {
    match result {
        Ok(_) => panic!("expected {expected}"),
        Err(error) => {
            let error = error.into();
            assert_eq!(error.code(), expected, "SQLSTATE {:?}", error.sqlstate());
        }
    }
}
