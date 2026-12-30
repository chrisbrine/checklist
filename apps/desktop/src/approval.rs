use crate::auth::{Pair, Session};
use anyhow::{Result, ensure};
use uuid::Uuid;
pub const SERVICE: &str = "https://127.0.0.1:59837";

pub async fn approval(session: &Session) -> Result<Pair> {
    use checklist_client_transport::http::{read_success, with_json};
    #[derive(serde::Deserialize)]
    struct Approval {
        server_id: Uuid,
        approval: Uuid,
        code: String,
    }
    ensure!(
        session.transport.origin() == SERVICE,
        "invalid smoke server"
    );
    let fingerprint = session.transport.key_store().public_key_fingerprint()?;
    let req = with_json(session.post("/fixture/approve"), &fingerprint)?;
    let approved: Approval = read_success(req).await?;
    Ok(Pair {
        server_id: approved.server_id,
        approval: approved.approval,
        code: approved.code.into(),
    })
}
