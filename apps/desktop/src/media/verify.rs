//! Host-side media original verification for visible-dwell proposals.
//! Reuses the native `media_original_read` / signed download / lease release
//! pipeline so SHA-256 and target revision are verified strictly in the host.
use super::{
    MediaHub,
    dwell::{CreditKey, MIN_DWELL, MotionKind},
};
use crate::{auth::Session, ipc::Signal, objects::Objects, window::Proxy};
use anyhow::{Context, Result, ensure};
use checklist_client_transport::{
    command::canonical_id,
    http::{read_success, with_json},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub struct VerifyStillJob {
    pub view: Uuid,
    pub key: CreditKey,
    pub cached_motion: Option<MotionKind>,
    pub media: MediaHub,
    pub proxy: Proxy,
}

impl VerifyStillJob {
    pub async fn run(self, session: &Session) -> Result<Value> {
        let verified_motion = match self.cached_motion {
            Some(motion) => verify_item_record(session, &self.key)
                .await
                .ok()
                .map(|()| motion),
            None => verify_target_and_bytes(session, &self.key).await.ok(),
        };
        let verified = verified_motion.is_some();
        let deadline = self
            .media
            .complete_verification(self.view, self.key, verified_motion);
        if let Some(delay) = deadline {
            let proxy = self.proxy.clone();
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                let _ = proxy.send_event(Signal::DwellTick);
            });
        }
        Ok(json!({"accepted": true, "verified": verified, "credited": false}))
    }
}

pub(crate) fn motion_for_mime(mime: &str) -> MotionKind {
    if mime.starts_with("video/") {
        MotionKind::MovingLoop {
            loop_duration: MIN_DWELL,
            playing: true,
            explicit_play: false,
        }
    } else {
        MotionKind::Still
    }
}

pub(crate) async fn verify_target_and_bytes(
    session: &Session,
    key: &CreditKey,
) -> Result<MotionKind> {
    verify_item_record(session, key).await?;
    canonical_id(&key.reference_id)?;
    let lease = acquire_lease(session, key).await?;
    let lease_id = lease["lease_id"]
        .as_str()
        .context("missing media lease ID")?;
    canonical_id(lease_id)?;
    let fetch = match verified_lease(key, &lease) {
        Ok(full) => Objects::signed(session, &full).await,
        Err(error) => Err(error),
    };
    release_media_lease(session, &key.project_id, lease_id).await?;
    let payload = fetch?;
    let mime = payload["type"]
        .as_str()
        .unwrap_or("application/octet-stream");
    Ok(motion_for_mime(mime))
}

async fn acquire_lease(session: &Session, key: &CreditKey) -> Result<Value> {
    let args = json!({
        "project_id": key.project_id,
        "round_id": key.round_id,
        "item_id": key.item_id,
        "target_id": key.target_id,
        "reference_id": key.reference_id,
        "representation": "lease",
        "seconds": 180,
    });
    let req = session.authorized(session.post("/v1/commands/media_original_read"));
    Ok(read_success(with_json(req, &args)?).await?)
}

async fn release_media_lease(session: &Session, project_id: &str, lease_id: &str) -> Result<()> {
    let body = json!({"project_id": project_id, "lease_id": lease_id});
    let req = session.authorized(session.post("/v1/commands/media_example_read_release"));
    let receipt: Value = read_success(with_json(req, &body)?).await?;
    ensure!(
        receipt["lease_id"] == lease_id
            && receipt["closed"] == true
            && matches!(receipt["state"].as_str(), Some("active" | "released")),
        "unconfirmed media lease release"
    );
    Ok(())
}

pub(crate) async fn verify_item_record(session: &Session, key: &CreditKey) -> Result<()> {
    let mut url = reqwest::Url::parse("https://localhost/v1/queries/media_item_get")?;
    url.query_pairs_mut()
        .append_pair("project_id", &key.project_id)
        .append_pair("round_id", &key.round_id)
        .append_pair("item_id", &key.item_id);
    let path = format!("{}?{}", url.path(), url.query().unwrap_or_default());
    let reply = session.transport.read(&path, None).await?;
    ensure!(reply.status == 200, "media item unavailable");
    let body: Value = serde_json::from_str(reply.body.as_deref().context("missing item body")?)?;
    let item = &body["data"];
    ensure!(
        item["project_id"] == key.project_id
            && item["round_id"] == key.round_id
            && item["id"] == key.item_id
            && item["revision"].as_i64() == Some(key.revision)
            && item["target"]["id"] == key.target_id,
        "media item identity mismatch"
    );
    let found = item["originals"]
        .as_array()
        .context("missing item originals")?
        .iter()
        .any(|row| {
            row["reference_id"] == key.reference_id
                && row["object_version"].as_i64() == Some(key.version)
                && row["sha256"] == key.sha256
        });
    ensure!(found, "media original not in current target");
    Ok(())
}

fn verified_lease(key: &CreditKey, lease: &Value) -> Result<Value> {
    let file = &lease["attachment"];
    ensure!(
        lease["reference_id"] == key.reference_id
            && file["id"] == key.reference_id
            && file["object_version"].as_i64() == Some(key.version)
            && file["sha256"] == key.sha256
            && file["size"]
                .as_u64()
                .is_some_and(|v| v <= checklist_client_transport::FRAME_BYTES as u64)
            && lease["expires_at"] == lease["transfer"]["expires_at"],
        "media lease identity mismatch"
    );
    Ok(json!({
        "transfer": lease["transfer"],
        "offset": 0,
        "length": file["size"],
        "size": file["size"],
        "sha256": key.sha256,
    }))
}
