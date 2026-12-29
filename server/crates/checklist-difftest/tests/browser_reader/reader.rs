use super::fixtures::{Fixture, Key};
use checklist_domain::identity::{Audience, Origin, encode_secret};
use checklist_store_core::Error;
use checklist_store_identity::browser::{BrowserPairFinish, BrowserPairStart};
use checklist_store_runtime::identity::{
    ApprovedEnrollment, BrowserApproval, BrowserPeer, BrowserRevoke, Credentials,
};
use serde_json::json;
use uuid::Uuid;

pub const ORIGIN: &str = "https://checklist-web.nalgrove.home.arpa:8444";
pub const LOGIN: &str = "browser-reader";
const REASON: &str = "synthetic reader qualification";

pub struct Reader {
    pub credentials: Credentials,
    pub key: Key,
    pub session: String,
}

impl Reader {
    pub fn peer(&self) -> BrowserPeer<'_> {
        BrowserPeer {
            login: LOGIN,
            origin: ORIGIN,
            session: &self.session,
        }
    }

    pub fn revoke(&self) -> BrowserRevoke {
        BrowserRevoke {
            issuer_id: self.credentials.issuer_id.clone(),
            expected_issuer_generation: 1,
            reason: REASON.into(),
        }
    }
}

pub async fn enroll(f: &Fixture) -> Reader {
    enroll_all(f).await
}

pub async fn enroll_projects(f: &Fixture, projects: serde_json::Value, seed_byte: u8) -> Reader {
    let issuer = Uuid::new_v4().to_string();
    let key = Key::new();
    let approved = approve_projects(f, &issuer, &key, projects).await;
    let session = encode_secret(&[seed_byte; 16]);
    let peer = BrowserPeer {
        login: LOGIN,
        origin: ORIGIN,
        session: &session,
    };
    Reader {
        credentials: pair(f, &approved, &issuer, &key, peer).await,
        key,
        session,
    }
}

/// A paired reader holds full installation owner authority on every project (CL-1032).
pub async fn enroll_all(f: &Fixture) -> Reader {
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

pub async fn approve(f: &Fixture, issuer: &str, key: &Key) -> ApprovedEnrollment {
    approve_projects(f, issuer, key, json!([])).await
}

pub async fn approve_projects(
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

/// Pair a reader; CL-1032 derives full owner scope directly from `checklist.projects`.
pub async fn pair(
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
    let store = f.service.credentials();
    let challenge = store.browser_pair_challenge(start, peer.clone());
    let challenge = challenge.await.unwrap();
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
    let refused = |finish: Finish| matches!(finish, Err(Error::Unauthorized));
    let wrong_key = store.browser_pair_finish(finish(&Key::new()), peer.clone());
    assert!(refused(wrong_key.await));
    let credentials = race_winner(tokio::join!(
        store.browser_pair_finish(finish(key), peer.clone()),
        store.browser_pair_finish(finish(key), peer.clone()),
    ));
    let replay = store.browser_pair_finish(finish(key), peer);
    assert!(refused(replay.await), "the approval must be spent");
    assert_paired_state(f, issuer).await;
    credentials
}

async fn assert_paired_state(f: &Fixture, issuer: &str) {
    let families: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.identity_token_families WHERE issuer_id=$1",
    )
    .bind(issuer)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(families, 1, "one approval must issue one credential family");
    let separate_grants: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.project_grants WHERE issuer_id=$1")
            .bind(issuer)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        separate_grants, 0,
        "browser_reader must never create separate project_grants rows (CL-1032)"
    );
}

type Finish = Result<Credentials, Error>;

/// The credentials of the one finish that committed. The other finish waits for the
/// winner's lock on the approval row. It then finds the approval spent, or stops first
/// at the store's 1,500 ms lock timeout (55P03) when the winner commits slowly.
fn race_winner(race: (Finish, Finish)) -> Credentials {
    let lost =
        |error: &Error| matches!(error, Error::Unauthorized) || error.sqlstate() == Some("55P03");
    match race {
        (Ok(credentials), Err(error)) | (Err(error), Ok(credentials)) if lost(&error) => {
            credentials
        }
        (first, second) => panic!(
            "exactly one pairing finish must commit: first {:?}, second {:?}",
            first.map(|_| "credentials"),
            second.map(|_| "credentials"),
        ),
    }
}
