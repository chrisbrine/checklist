use crate::{
    assembly::{Assembly, binding},
    identity_fixture::{Key, PROJECT},
};
use checklist_store_identity::Credentials;
use reqwest::StatusCode;
use serde_json::Value;

pub(super) async fn new_worker(server: &Assembly, session: &str, caps: &[&str]) -> Credentials {
    enroll_worker(server, &server.machine(caps).await, session, caps).await
}

pub(super) async fn enroll_worker(
    server: &Assembly,
    (key, machine): &(Key, Credentials),
    session: &str,
    caps: &[&str],
) -> Credentials {
    server
        .enroll(machine, key, &binding("worker", session, caps))
        .await
}

pub(super) async fn owner_project_json(
    server: &Assembly,
    method: &str,
    args: &Value,
    status: StatusCode,
) -> Value {
    let reply = server.owner_command(method, Some(PROJECT), args).await;
    crate::assembly::response_json(reply, status).await.1
}
