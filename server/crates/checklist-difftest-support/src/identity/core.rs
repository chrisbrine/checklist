#[path = "signing.rs"]
mod signing;

use super::approval::machine_approval;
use checklist_domain::identity::{
    Audience, EnrollmentPurpose, EnrollmentTarget, KeyPurpose, MachineApproval, Origin, Permission,
};
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::{Identity, InitialMode};
use checklist_store_identity::{ApprovedEnrollment, Credentials, OperatorAuthority};
use checklist_store_runtime::{
    Store,
    identity::{IdentityService, fixture::credentials},
};
use serde_json::json;
pub use signing::{
    Key, Signed, apply_signed_headers, command_digest, native_binding, pair, pair_finish,
    pair_start, sign_command, sign_command_as,
};
use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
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
    pub fn new() -> Pin<Box<dyn Future<Output = Self> + Send>> {
        Box::pin(Self::new_inner())
    }

    async fn new_inner() -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let endpoint = disposable_endpoint();
        let database = checklist_test_pg::clone_migrated_database(&endpoint, "identity").await;
        let (pool, checkouts) = checklist_test_pg::counted_pool(endpoint.database(&database)).await;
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
        let (fixture, _, _) = Self::with_owner_material(pool, identity, checkouts).await;
        fixture
    }

    pub async fn with_owner_material(
        pool: PgPool,
        identity: Identity,
        checkouts: Arc<AtomicUsize>,
    ) -> (Self, Vec<u8>, Vec<u8>) {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let store = fixture_store(pool.clone(), identity);
        let (service, operator) = identity_service(store.clone());
        let ((owner_key, owner_pkcs8), (recovery_key, recovery_pkcs8)) =
            (Key::new_with_pkcs8(), Key::new_with_pkcs8());
        let target = owner_key.target(OWNER_ID, KeyPurpose::OwnerSigning);
        let approved = credentials(&service)
            .approve_first_owner(&operator, OWNER_PRINCIPAL, recovery_key.public(), target)
            .await
            .expect("restricted first owner approval");
        let owner = pair(&service, Audience::Owner, &approved, &owner_key).await;
        let service = Arc::new(service);
        let fixture = Self {
            pool,
            store,
            service,
            operator,
            owner_key,
            recovery_key,
            owner,
            checkouts,
        };
        (fixture, owner_pkcs8, recovery_pkcs8)
    }

    pub fn from_seed(
        pool: PgPool,
        identity: Identity,
        owner_pkcs8: &[u8],
        recovery_pkcs8: &[u8],
        owner: Credentials,
        checkouts: Arc<AtomicUsize>,
    ) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let store = fixture_store(pool.clone(), identity);
        let (service, operator) = identity_service(store.clone());
        Self {
            pool,
            store,
            service: Arc::new(service),
            operator,
            owner_key: Key::from_pkcs8(owner_pkcs8),
            recovery_key: Key::from_pkcs8(recovery_pkcs8),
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

    pub fn enroll_machine_target<'a>(
        &'a self,
        key: &'a Key,
        target: EnrollmentTarget,
        approval: MachineApproval,
    ) -> Pin<Box<dyn Future<Output = Credentials> + Send + 'a>> {
        Box::pin(async move {
            let approved = self.approve_machine(target, approval).await;
            pair(&self.service, Audience::Machine, &approved, key).await
        })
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
    checklist_test_pg::disposable_endpoint()
}

pub async fn create_disposable_database(endpoint: &PgConnectOptions) -> String {
    checklist_test_pg::create_disposable_database(endpoint, "identity").await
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
