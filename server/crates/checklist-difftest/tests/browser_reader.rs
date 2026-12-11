#[path = "identity_support/core.rs"]
pub mod fixtures;
#[path = "browser_reader/ingress.rs"]
mod ingress;
#[path = "browser_reader/partial.rs"]
mod partial;

use checklist_domain::identity::{Audience, BrowserCapability, Origin, encode_secret};
use checklist_store_activity_service::events::{Wake, WakeListener};
use checklist_store_core::{AuthError, Error};
use checklist_store_identity::browser::{
    BrowserGrantChange, BrowserGrantRevocation, BrowserPairFinish, BrowserPairStart,
};
use checklist_store_runtime::identity::{
    ApprovedEnrollment, BrowserApproval, BrowserPeer, BrowserRevoke, BrowserScopeChange,
    Credentials, RefreshFinish,
};
use fixtures::{Fixture, Key, OWNER_ID, PROJECT};
use serde_json::json;
use uuid::Uuid;

const ORIGIN: &str = "https://checklist-web.nalgrove.home.arpa:8444";
const LOGIN: &str = "browser-reader";
const REASON: &str = "synthetic reader qualification";

struct Reader {
    credentials: Credentials,
    key: Key,
    session: String,
}

impl Reader {
    fn peer(&self) -> BrowserPeer<'_> {
        BrowserPeer {
            login: LOGIN,
            origin: ORIGIN,
            session: &self.session,
        }
    }

    fn set_scope(&self, expected: i64) -> BrowserScopeChange {
        BrowserScopeChange {
            issuer_id: self.credentials.issuer_id.clone(),
            expected_issuer_generation: 1,
            projects: vec![BrowserGrantChange {
                project_id: PROJECT.into(),
                capabilities: vec![BrowserCapability::ProjectsRead],
                expected_generation: Some(expected),
            }],
            reason: REASON.into(),
        }
    }

    fn revoke(&self, grant: Option<BrowserGrantRevocation>) -> BrowserRevoke {
        BrowserRevoke {
            issuer_id: self.credentials.issuer_id.clone(),
            expected_issuer_generation: 1,
            grant,
            reason: REASON.into(),
        }
    }
}

async fn enroll(f: &Fixture) -> Reader {
    let issuer = Uuid::new_v4().to_string();
    let session = encode_secret(&[7; 16]);
    let peer = BrowserPeer {
        login: LOGIN,
        origin: ORIGIN,
        session: &session,
    };
    let key = Key::new();
    let approved = approve(f, &issuer, &key).await;
    let credentials = pair(f, &approved, &issuer, &key, peer).await;
    assert_eq!(credentials.audience, Audience::Browser);
    assert_eq!(credentials.expires_in, 600);
    Reader {
        credentials,
        key,
        session,
    }
}

async fn approve(f: &Fixture, issuer: &str, key: &Key) -> ApprovedEnrollment {
    approve_projects(
        f,
        issuer,
        key,
        json!([{"project_id":PROJECT,"capabilities":["tickets_read","events_read","projects_read"]}]),
    )
    .await
}

async fn approve_projects(
    f: &Fixture,
    issuer: &str,
    key: &Key,
    projects: serde_json::Value,
) -> ApprovedEnrollment {
    let input: BrowserApproval = serde_json::from_value(json!({
        "issuer_id":issuer,"login":LOGIN,"web_origin":ORIGIN,"fingerprint":key.public().fingerprint(),
        "projects":projects,
        "reason":REASON,
    })).unwrap();
    f.service
        .approve_browser_reader(&f.operator, input, &Origin::parse(ORIGIN).unwrap())
        .await
        .unwrap()
}

async fn pair(
    f: &Fixture,
    approved: &ApprovedEnrollment,
    issuer: &str,
    key: &Key,
    peer: BrowserPeer<'_>,
) -> Credentials {
    let start = BrowserPairStart {
        approval_id: approved.approval_id,
        code: approved.code.clone(),
        issuer_id: issuer.to_owned(),
        public_key: key.public(),
    };
    let challenge = f
        .service
        .credentials()
        .browser_pair_challenge(start, peer.clone())
        .await
        .unwrap();
    assert_eq!(challenge.envelope.purpose, "browser_gateway_pair");
    assert_eq!(
        challenge.envelope.method,
        "POST /v1/auth/browser/pair/finish"
    );
    let mut envelope = challenge.envelope;
    envelope.command_id = Uuid::new_v4();
    let finish = |key: &Key| BrowserPairFinish {
        approval_id: approved.approval_id,
        code: approved.code.clone(),
        issuer_id: issuer.to_owned(),
        public_key: key.public(),
        challenge_id: envelope.challenge_id,
        command_id: envelope.command_id,
        signature: key.sign(&envelope),
    };
    assert!(matches!(
        f.service
            .credentials()
            .browser_pair_finish(finish(&Key::new()), peer.clone())
            .await,
        Err(Error::Unauthorized)
    ));
    let (first, second) = tokio::join!(
        f.service
            .credentials()
            .browser_pair_finish(finish(key), peer.clone()),
        f.service
            .credentials()
            .browser_pair_finish(finish(key), peer),
    );
    match (first, second) {
        (Ok(credentials), Err(Error::Unauthorized))
        | (Err(Error::Unauthorized), Ok(credentials)) => credentials,
        _ => panic!("exactly one pairing finish must commit"),
    }
}

#[tokio::test]
async fn browser_pairing_rotation_spent_refresh_and_native_separation() {
    let f = Fixture::new().await;
    let reader = enroll(&f).await;
    let browser = &reader.credentials;
    let service = &f.service;
    assert_eq!(
        service
            .authenticate(&f.owner.access_token, Audience::Owner)
            .await
            .unwrap()
            .issuer_id(),
        OWNER_ID
    );
    assert!(
        service
            .authenticate(&browser.access_token, Audience::Browser)
            .await
            .is_err()
    );
    assert!(
        service
            .authenticate(&browser.access_token, Audience::Owner)
            .await
            .is_err()
    );
    assert!(
        service
            .authenticate(&browser.access_token, Audience::Agent)
            .await
            .is_err()
    );
    assert!(
        service
            .authenticate(&browser.access_token, Audience::Machine)
            .await
            .is_err()
    );
    assert!(
        service
            .refresh_challenge(&browser.refresh_token)
            .await
            .is_err()
    );

    let rotated = refresh(&f, &reader).await;
    assert!(service.inspect_bearer(&browser.access_token).await.is_err());
    service.inspect_bearer(&rotated.access_token).await.unwrap();
    let mut wakes = WakeListener::connect_browser_pool(&f.pool).await.unwrap();
    assert!(matches!(
        service
            .credentials()
            .browser_refresh_challenge(&browser.refresh_token, reader.peer())
            .await,
        Err(AuthError::Unauthenticated)
    ));
    assert_wake(&mut wakes).await;
    assert!(service.inspect_bearer(&rotated.access_token).await.is_err());
}

async fn refresh(f: &Fixture, reader: &Reader) -> Credentials {
    let credentials = f.service.credentials();
    let token = &reader.credentials.refresh_token;
    let mut envelope = credentials
        .browser_refresh_challenge(token, reader.peer())
        .await
        .unwrap()
        .envelope;
    assert_eq!(envelope.purpose, "token_refresh");
    assert_eq!(envelope.method, "POST /v1/auth/browser/token/refresh");
    envelope.command_id = Uuid::new_v4();
    let finish = || RefreshFinish {
        challenge_id: envelope.challenge_id,
        command_id: envelope.command_id,
        signature: reader.key.sign(&envelope),
        binding: None,
    };
    let other_session = encode_secret(&[8; 16]);
    let other = BrowserPeer {
        session: &other_session,
        ..reader.peer()
    };
    assert!(
        credentials
            .browser_refresh_finish(token, finish(), other)
            .await
            .is_err()
    );
    credentials
        .browser_refresh_finish(token, finish(), reader.peer())
        .await
        .unwrap()
}

#[tokio::test]
async fn browser_scope_revoke_and_authority_epoch_fence_credentials() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = enroll(&f).await;
    assert_scope_and_issuer_revocation(&f, &reader).await;
    assert_epoch_fence(&f).await;
}

async fn assert_scope_and_issuer_revocation(f: &Fixture, reader: &Reader) {
    let mut wakes = WakeListener::connect_browser_pool(&f.pool).await.unwrap();
    let scope = f
        .service
        .set_browser_reader_scope(&f.operator, reader.set_scope(1))
        .await
        .unwrap();
    assert_eq!(scope["projects"].as_array().unwrap().len(), 1);
    assert_wake(&mut wakes).await;
    assert!(matches!(
        f.service
            .set_browser_reader_scope(&f.operator, reader.set_scope(1))
            .await,
        Err(Error::Conflict)
    ));
    let revocation = BrowserGrantRevocation {
        project_id: PROJECT.into(),
        expected_generation: 2,
    };
    let result = f
        .service
        .revoke_browser_reader(&f.operator, reader.revoke(Some(revocation)))
        .await
        .unwrap();
    assert_eq!(result["generation"], 3);
    assert_wake(&mut wakes).await;
    let (tx, read) = f
        .service
        .browser_snapshot(&reader.credentials.access_token, reader.peer())
        .await
        .unwrap();
    assert!(read.grants().is_empty());
    tx.commit().await.unwrap();

    assert_issuer_revoked(f, reader, &mut wakes).await;
}

async fn assert_issuer_revoked(f: &Fixture, reader: &Reader, wakes: &mut WakeListener) {
    f.service
        .revoke_browser_reader(&f.operator, reader.revoke(None))
        .await
        .unwrap();
    assert_wake(wakes).await;
    assert!(
        f.service
            .inspect_bearer(&reader.credentials.access_token)
            .await
            .is_err()
    );
}

async fn assert_epoch_fence(f: &Fixture) {
    let successor = enroll(f).await;
    let mut wakes = WakeListener::connect_browser_pool(&f.pool).await.unwrap();
    sqlx::query("UPDATE checklist.installation SET authority_epoch=authority_epoch+1")
        .execute(&f.pool)
        .await
        .unwrap();
    assert_wake(&mut wakes).await;
    assert!(
        f.service
            .inspect_bearer(&successor.credentials.access_token)
            .await
            .is_err()
    );
}

async fn assert_wake(listener: &mut WakeListener) {
    let signal = tokio::time::timeout(std::time::Duration::from_secs(2), listener.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(signal, Wake::BrowserAuthority);
}
