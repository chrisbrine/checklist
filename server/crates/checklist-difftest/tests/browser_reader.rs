#[path = "identity_support/core.rs"]
pub mod fixtures;
#[path = "browser_reader/ingress.rs"]
mod ingress;
#[path = "browser_reader/many.rs"]
mod many;
#[path = "browser_reader/parity.rs"]
mod parity;
#[path = "browser_reader/partial.rs"]
mod partial;

#[path = "browser_reader/net.rs"]
pub mod net;
#[path = "browser_reader/reader.rs"]
pub mod reader;
#[path = "browser_reader/seed.rs"]
pub mod seed;
use reader::{LOGIN, ORIGIN, Reader, approve, approve_projects, enroll, pair};

use checklist_domain::identity::{Audience, encode_secret};
use checklist_store_activity_service::events::{Wake, WakeListener};
use checklist_store_core::{AuthError, Error};
use checklist_store_identity::browser::BrowserGrantRevocation;
use checklist_store_runtime::identity::{BrowserPeer, Credentials, RefreshFinish};
use fixtures::{Fixture, Key, OWNER_ID, PROJECT};
use uuid::Uuid;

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
