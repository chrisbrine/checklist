//! Loopback HTTPS regressions for `L347` command ID mapping, receipt reconciliation,
//! reserved `media_bulk_apply` `chunk.command_id`, and `command_outcome` parity (`F1`/`F5`).
use super::{
    MediaHub, MediaNotice,
    intake_fixture::PROJECT,
    intake_tls::{MockAuth, ok_json, spawn_mock},
};
use crate::{auth::Session, journal::Intent};
use anyhow::{Context, Result, ensure};
use checklist_desktop_core::TransportReply;
use hyper::body::Bytes;
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Clone, Copy)]
enum DecideMode {
    DropAfterApply,
    DropBeforeApply,
    ExpiredAfterDrop,
    Unknown409,
    Rejected409,
}

struct ReconcileMock {
    auth: MockAuth,
    decide_mode: DecideMode,
    item_revision: i64,
    reserved_chunk_cmd: Uuid,
    receipts: HashMap<Uuid, (u16, Value)>,
}

impl ReconcileMock {
    fn new(origin: String, server: Uuid) -> Self {
        Self {
            auth: MockAuth::new(origin, server),
            decide_mode: DecideMode::DropAfterApply,
            item_revision: 2,
            reserved_chunk_cmd: Uuid::new_v4(),
            receipts: HashMap::new(),
        }
    }

    fn route(
        &mut self,
        parts: hyper::http::request::Parts,
        body: Bytes,
    ) -> Result<(u16, String, Vec<u8>)> {
        if let Some(reply) = self.auth.handle_owner_auth(&parts, &body)? {
            return Ok(reply);
        }
        let path = parts.uri.path();
        match path {
            "/v1/queries/media_item_get" => ok_json(json!({"data": {
                "id": "i-1", "round_id": "r-1", "project_id": PROJECT, "revision": self.item_revision,
                "target": {"id": "t-1", "review_basis_signature": "sig-1"}
            }})),
            "/v1/commands/media_decide" => {
                self.handle_decide(&parts.headers, &serde_json::from_slice(&body)?)
            }
            "/v1/commands/media_bulk_apply" => {
                self.handle_bulk_apply(&parts.headers, &serde_json::from_slice(&body)?)
            }
            _ if path.starts_with("/v1/commands/") => self.handle_receipt(path),
            _ => anyhow::bail!("unexpected path {path}"),
        }
    }

    fn handle_decide(&mut self, h: &hyper::HeaderMap, v: &Value) -> Result<(u16, String, Vec<u8>)> {
        ensure!(h.get("checklist-command-admission").is_some(), "admission");
        let sid = self.auth.admission;
        self.auth.verify_signed(h, "media_decide", sid, v)?;
        match self.decide_mode {
            DecideMode::DropAfterApply => {
                self.item_revision += 1;
                self.receipts.insert(sid, (200, json!({
                    "command_id": sid, "command_outcome": "succeeded",
                    "data": {"project_id": PROJECT, "id": "dec-1"},
                    "reconciliation": {"definitive": true, "outcome": "applied", "command_id": sid, "project_id": PROJECT, "method": "media_decide"}
                })));
                json_reply(502, json!({"error": {"code": "UPSTREAM"}}))
            }
            DecideMode::DropBeforeApply => {
                self.item_revision += 1;
                json_reply(502, json!({"error": {"code": "UPSTREAM"}}))
            }
            DecideMode::ExpiredAfterDrop => {
                self.receipts.insert(sid, (410, json!({
                    "error": {"code": "COMMAND_RESULT_EXPIRED"},
                    "reconciliation": {"command_id": sid, "project_id": PROJECT, "method": "media_decide", "outcome": "expired"}
                })));
                json_reply(502, json!({"error": {"code": "UPSTREAM"}}))
            }
            DecideMode::Unknown409 => json_reply(
                409,
                json!({
                    "command_id": sid, "command_outcome": "unknown", "error": {"code": "OPERATION_INTERRUPTED"}
                }),
            ),
            DecideMode::Rejected409 => json_reply(
                409,
                json!({
                    "command_id": sid, "command_outcome": "rejected", "error": {"code": "MEDIA_NOT_INSPECTED"}
                }),
            ),
        }
    }

    fn handle_bulk_apply(
        &mut self,
        h: &hyper::HeaderMap,
        v: &Value,
    ) -> Result<(u16, String, Vec<u8>)> {
        ensure!(
            h.get("checklist-command-admission").is_none(),
            "no admission"
        );
        let cmd = Uuid::parse_str(h["checklist-command-id"].to_str()?)?;
        self.auth.verify_signed(h, "media_bulk_apply", cmd, v)?;
        if cmd != self.reserved_chunk_cmd {
            return json_reply(
                409,
                json!({
                    "command_id": cmd, "command_outcome": "rejected",
                    "error": {"code": "IDEMPOTENCY_CONFLICT"}
                }),
            );
        }
        ok_json(json!({
            "command_id": cmd, "command_outcome": "succeeded",
            "data": {"id": "c-1", "chunk": {"id": "c-1", "command_id": cmd, "state": "committed"}, "decisions": []}
        }))
    }

    fn handle_receipt(&self, path: &str) -> Result<(u16, String, Vec<u8>)> {
        let id = Uuid::parse_str(path.strip_prefix("/v1/commands/").context("id")?)?;
        if let Some((status, body)) = self.receipts.get(&id) {
            return json_reply(*status, body.clone());
        }
        json_reply(
            404,
            json!({
                "error": {"code": "NOT_FOUND"},
                "reconciliation": {"outcome": "unavailable", "stop_condition": {"reason": "not_found"}}
            }),
        )
    }
}

fn json_reply(status: u16, body: Value) -> Result<(u16, String, Vec<u8>)> {
    Ok((
        status,
        "application/json".into(),
        body.to_string().into_bytes(),
    ))
}

fn decide_intent(expected_item_rev: i64) -> Intent {
    Intent {
        route: "media_decide".into(),
        project: Some(PROJECT.into()),
        args: json!({
            "round_id": "r-1", "expected_revision": 3, "observed_context_token": "tok-1",
            "items": [{"item_id": "i-1", "expected_revision": expected_item_rev}],
            "disposition": "accepted",
        }),
    }
}

async fn read_path(
    hub: &MediaHub,
    view: Uuid,
    session: &Session,
    path: &str,
) -> (TransportReply, Option<MediaNotice>) {
    hub.read_and_observe_raw(view, session, path, "")
        .await
        .unwrap()
}

fn parse_reply(reply: &TransportReply) -> Value {
    serde_json::from_str(reply.body.as_deref().unwrap()).unwrap()
}

#[tokio::test]
async fn interrupted_media_decide_reconciles_applied_and_syncs_journal() {
    let (session, mock) = spawn_mock(ReconcileMock::new, ReconcileMock::route).await;
    let hub = MediaHub::default();
    let (win_a, win_b, page_id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (res, notice) = hub
        .execute_command_raw(win_a, &session, decide_intent(2), page_id)
        .await;
    assert!(res.is_err() && notice.is_none() && hub.desk_pending_count() == 1);
    assert_ne!(mock.lock().unwrap().auth.admission, page_id);

    // Wrong project scope must not remap or settle.
    let wrong_url = format!("/v1/commands/{page_id}?project_id=foreign");
    let (wrong, n0) = read_path(&hub, win_b, &session, &wrong_url).await;
    assert!(wrong.status == 404 && n0.is_none() && hub.desk_pending_count() == 1);

    // Even after item.revision bumps, GET /v1/commands/{page_id} maps to server_id and returns 200.
    let item_url =
        format!("/v1/queries/media_item_get?project_id={PROJECT}&round_id=r-1&item_id=i-1");
    read_path(&hub, win_b, &session, &item_url).await;
    let ok_url = format!("/v1/commands/{page_id}?project_id={PROJECT}");
    let (rec, settled) = read_path(&hub, win_b, &session, &ok_url).await;
    assert_eq!(rec.status, 200);
    let body = parse_reply(&rec);
    assert_eq!(body["command_id"], page_id.to_string());
    assert_eq!(body["reconciliation"]["command_id"], page_id.to_string());
    assert_eq!(body["reconciliation"]["outcome"], "applied");
    assert!(settled.is_some() && hub.desk_pending_count() == 0);
    assert_eq!(
        decide_intent(2)
            .submit(&session, page_id)
            .await
            .unwrap()
            .status,
        200
    );
}

#[tokio::test]
async fn interrupted_media_decide_reconciles_expired_and_two_step_absent() {
    let (session, mock) = spawn_mock(ReconcileMock::new, ReconcileMock::route).await;
    let hub = MediaHub::default();
    let (win_a, win_b) = (Uuid::new_v4(), Uuid::new_v4());

    mock.lock().unwrap().decide_mode = DecideMode::ExpiredAfterDrop;
    let exp_id = Uuid::new_v4();
    assert!(
        hub.execute_command_raw(win_a, &session, decide_intent(2), exp_id)
            .await
            .0
            .is_err()
    );
    let exp_url = format!("/v1/commands/{exp_id}?project_id={PROJECT}");
    let (exp, n_exp) = read_path(&hub, win_b, &session, &exp_url).await;
    assert_eq!(exp.status, 410);
    assert_eq!(
        parse_reply(&exp)["reconciliation"]["command_id"],
        exp_id.to_string()
    );
    assert!(n_exp.is_some() && hub.desk_pending_count() == 0);

    mock.lock().unwrap().decide_mode = DecideMode::DropBeforeApply;
    let miss_id = Uuid::new_v4();
    assert!(
        hub.execute_command_raw(win_a, &session, decide_intent(2), miss_id)
            .await
            .0
            .is_err()
    );
    let miss_url = format!("/v1/commands/{miss_id}?project_id={PROJECT}");
    let (r1, n1) = read_path(&hub, win_b, &session, &miss_url).await;
    assert!(r1.status == 404 && n1.is_none() && hub.desk_pending_count() == 1);
    let item_url =
        format!("/v1/queries/media_item_get?project_id={PROJECT}&round_id=r-1&item_id=i-1");
    read_path(&hub, win_b, &session, &item_url).await;
    let (r2, n2) = read_path(&hub, win_b, &session, &miss_url).await;
    assert!(r2.status == 404 && n2.is_some() && hub.desk_pending_count() == 0);
}

#[tokio::test]
async fn media_bulk_apply_preserves_reserved_chunk_id_and_refusal_outcomes_match_desk() {
    let (session, mock) = spawn_mock(ReconcileMock::new, ReconcileMock::route).await;
    let hub = MediaHub::default();
    let win = Uuid::new_v4();
    let reserved = mock.lock().unwrap().reserved_chunk_cmd;
    let bulk_intent = Intent {
        route: "media_bulk_apply".into(),
        project: Some(PROJECT.into()),
        args: json!({"operation_id": "op-1", "chunk_id": "c-1"}),
    };
    let (ok_res, ok_notice) = hub
        .execute_command_raw(win, &session, bulk_intent.clone(), reserved)
        .await;
    assert_eq!(ok_res.unwrap().status, 200);
    assert!(ok_notice.is_some() && mock.lock().unwrap().auth.admissions_called == 0);

    let bad_id = Uuid::new_v4();
    let (bad_res, bad_notice) = hub
        .execute_command_raw(win, &session, bulk_intent, bad_id)
        .await;
    let bad = bad_res.unwrap();
    assert_eq!(bad.status, 409);
    let bad_body = parse_reply(&bad);
    assert_eq!(bad_body["command_id"], bad_id.to_string());
    assert_eq!(bad_body["command_outcome"], "rejected");
    assert_eq!(bad_body["error"]["code"], "IDEMPOTENCY_CONFLICT");
    assert!(bad_notice.is_some() && hub.desk_pending_count() == 0);

    mock.lock().unwrap().decide_mode = DecideMode::Rejected409;
    let (rej_res, rej_notice) = hub
        .execute_command_raw(win, &session, decide_intent(2), Uuid::new_v4())
        .await;
    assert_eq!(
        parse_reply(&rej_res.unwrap())["command_outcome"],
        "rejected"
    );
    assert!(rej_notice.is_some() && hub.desk_pending_count() == 0);

    mock.lock().unwrap().decide_mode = DecideMode::Unknown409;
    let (unk_res, unk_notice) = hub
        .execute_command_raw(win, &session, decide_intent(2), Uuid::new_v4())
        .await;
    assert!(unk_res.is_err() && unk_notice.is_none() && hub.desk_pending_count() == 1);
}
