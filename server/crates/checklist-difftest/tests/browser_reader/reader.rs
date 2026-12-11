use super::fixtures::{Fixture, Key, PROJECT};
use checklist_domain::identity::{Audience, BrowserCapability, Origin, encode_secret};
use checklist_store_core::Error;
use checklist_store_identity::browser::{
    BrowserGrantChange, BrowserGrantRevocation, BrowserPairFinish, BrowserPairStart,
};
use checklist_store_runtime::identity::{
    ApprovedEnrollment, BrowserApproval, BrowserPeer, BrowserRevoke, BrowserScopeChange,
    Credentials,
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

    pub fn set_scope(&self, expected: i64) -> BrowserScopeChange {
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

    pub fn revoke(&self, grant: Option<BrowserGrantRevocation>) -> BrowserRevoke {
        BrowserRevoke {
            issuer_id: self.credentials.issuer_id.clone(),
            expected_issuer_generation: 1,
            grant,
            reason: REASON.into(),
        }
    }
}

pub async fn enroll(f: &Fixture) -> Reader {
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
    approve_projects(
        f,
        issuer,
        key,
        json!([{"project_id":PROJECT,"capabilities":["tickets_read","events_read","projects_read"]}]),
    )
    .await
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
