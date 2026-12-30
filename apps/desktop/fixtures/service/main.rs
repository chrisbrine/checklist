//! Disposable loopback-only PostgreSQL 19 and checklist-server integration driver.
//! Run a fresh process per device. No SQL or approval endpoint is built into the client.
mod inbox;
mod ingress;
#[path = "../../../../server/crates/checklist-difftest/tests/browser_owner/mock_s3.rs"]
mod mock_s3;

use axum::{Json, http::StatusCode, response::IntoResponse};
use checklist_api_registry::registry::{Config, Registry};
use checklist_domain::identity::{Attestor, Digest, EnrollmentTarget, KeyPurpose, Origin};
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::{Identity, InitialMode};
use checklist_store_runtime::{
    Store,
    identity::{IdentityService, OperatorAuthority, fixture::credentials},
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgConnectOptions};
use std::sync::{Arc, LazyLock};
use tokio::sync::Semaphore;
use uuid::Uuid;

const ADDRESS: &str = "127.0.0.1:59837";
const ORIGIN: &str = "https://127.0.0.1:59837";
const VERIFIER: [u8; 32] = [42; 32];

struct Fixture {
    pool: PgPool,
    store: Arc<Store>,
    service: Arc<IdentityService>,
    operator: OperatorAuthority,
}

impl Fixture {
    async fn create() -> Self {
        let options: PgConnectOptions = std::env::var("CHECKLIST_TEST_DATABASE_URL")
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(options.get_host(), "127.0.0.1");
        let admin = PgPool::connect_with(options.clone()).await.unwrap();
        let version: String = sqlx::query_scalar("SHOW server_version_num")
            .fetch_one(&admin)
            .await
            .unwrap();
        assert_eq!(version.parse::<u32>().unwrap() / 10000, 19);
        let name = format!("desktop_{}", Uuid::new_v4().simple());
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&admin)
            .await
            .unwrap();
        let pool = PgPool::connect_with(options.database(&name)).await.unwrap();
        let identity = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        Store::migrate(&pool, checklist_store_migrations::migrator())
            .await
            .unwrap();
        Store::initialize(&pool, identity, InitialMode::Writable)
            .await
            .unwrap();
        let store = Arc::new(Store::for_verified_primary(
            pool.clone(),
            identity,
            AdmissionKey::new(&[53; 32]),
        ));
        store.prepare_event_window().await.unwrap();
        let (service, operator) =
            IdentityService::new(store.clone(), Origin::parse(ORIGIN).unwrap(), &VERIFIER, 1)
                .unwrap();
        Self {
            pool,
            store,
            service: Arc::new(service),
            operator,
        }
    }

    async fn approve(&self, fingerprint: Digest) -> Json<Value> {
        let target = EnrollmentTarget {
            issuer_id: "a0328d08-e837-4dc8-93ff-579b4125eafd".into(),
            fingerprint,
            generation: None,
            purpose: KeyPurpose::OwnerSigning,
        };
        let recovery = Attestor::from_pkcs8(&Attestor::generate_key().unwrap()).unwrap();
        let auth = credentials(&self.service)
            .approve_first_owner(
                &self.operator,
                "fixture-owner",
                recovery.public_key(),
                target,
            )
            .await
            .unwrap();
        Json(
            json!({"server_id":self.store.identity().server_id,"approval":auth.approval_id,"code":auth.code}),
        )
    }

    async fn seed(&self) {
        sqlx::raw_sql("INSERT INTO checklist.projects
          (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,
           settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
          VALUES ('desktop-smoke',1,'Native smoke','DS','owner_only',1,1,1,1,30,2,2,1);
          INSERT INTO checklist.project_removal_fences(project_id) VALUES ('desktop-smoke');
          INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
          VALUES ('desktop-smoke','a0328d08-e837-4dc8-93ff-579b4125eafd',1,'[]');
          INSERT INTO checklist.statuses (project_id,id,revision,name,category,sort_order)
          VALUES ('desktop-smoke','ready',1,'Ready','queued',1);
          INSERT INTO checklist.epics(project_id,id,key,revision,name)
          VALUES ('desktop-smoke','epic','DS-E1',1,'Desktop');
          INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
          VALUES ('desktop-smoke','ticket-one','DS-1',1,'epic','ready','First','ready');")
            .execute(&self.pool).await.unwrap();
    }

    async fn registry(&self, s3: &mock_s3::MockS3Server) -> Registry {
        static RESERVE: LazyLock<Arc<Semaphore>> =
            LazyLock::new(|| Arc::new(Semaphore::new(64 * 1024 * 1024)));
        let mut objects = s3.services(self);
        let buckets = checklist_object_operations::backend::BucketNames::new(
            mock_s3::MANAGED,
            mock_s3::EXPORTS,
        )
        .unwrap();
        let signer = checklist_object_operations::backend::Signer::new(
            ORIGIN,
            "us-east-1",
            "fixture-media-key",
            "fixture-media-secret",
            buckets.clone(),
        )
        .unwrap();
        objects.objects = Arc::new(checklist_object_operations::versions::Objects::new(
            buckets,
            (*objects.maintenance).clone(),
            Some(signer),
        ));
        let config = Config {
            pool: self.pool.clone(),
            store: self.store.clone(),
            identity: self.service.clone(),
            verifier: VERIFIER,
            cursor_key: [73; 32],
            key_version: 1,
            origin: Origin::parse(ORIGIN).unwrap(),
            transfer_origin: None,
            objects: Some(objects),
        };
        Registry::new(
            config,
            inbox::wakes(&self.pool).await,
            |_, value| {
                let mut response = Json(value).into_response();
                response
                    .extensions_mut()
                    .insert(checklist_api::base::BoundedRawOutput);
                response
            },
            |_, _| StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            |_, bytes| {
                RESERVE
                    .clone()
                    .try_acquire_many_owned(bytes.try_into().ok()?)
                    .ok()
            },
        )
    }
}

#[tokio::main]
async fn main() {
    rustls::crypto::ring::default_provider()
        .install_default()
        .unwrap();
    let fixture = Arc::new(Fixture::create().await);
    let s3 = mock_s3::MockS3Server::start().await;
    ingress::serve(fixture, &s3).await;
}
