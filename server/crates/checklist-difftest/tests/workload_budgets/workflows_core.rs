//! Core workflows: reads, claims (productive, contended, lock-wait), and change feeds.

use super::fixture::{CANARY_RAW_ARG, WorkloadFixture};
use super::runner::{StepOutcome, WorkflowMeasurement, measure_workflow};
use crate::identity_fixture::PROJECT;
use checklist_domain::identity::{Audience, BrowserCapability};
use checklist_store_activity_service::activity::ChangesQuery;
use checklist_store_admission::{ReceiptOutcome, Terminal};
use checklist_store_projects::Read;
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{
        ActivityAuthority, BrowserBody, BrowserReadSpec, Mutation,
        browser_protocol::{ReadKind, ReadPath, ReadQuery},
    },
};
use serde_json::{Value, json};
use std::time::Duration;

pub(crate) async fn run_reads(wf: &WorkloadFixture) -> Vec<WorkflowMeasurement> {
    let tok = &wf.agent_a.access_token;
    let list_args = json!({"limit": 50, "detail_level": "compact"});
    let _ =
        wf.f.service
            .read_project_resource(tok, Read::Tickets(Some(PROJECT)), &list_args)
            .await
            .unwrap();
    let m_list = measure_workflow(wf, "read_ticket_page_compact", "reads", || async {
        let view =
            wf.f.service
                .read_project_resource(tok, Read::Tickets(Some(PROJECT)), &list_args)
                .await
                .unwrap();
        let rows = view.data["tasks"].as_array().map_or(0, Vec::len) as u64;
        assert!(
            rows > 0,
            "compact ticket list returned 0 rows: {}",
            view.data
        );
        StepOutcome {
            useful_results: rows,
            empty_claims: 0,
            app_result_bytes: serde_json::to_vec(&view.data).unwrap().len() as u64,
        }
    })
    .await;

    let ctx_args = json!({"task_id": "t-q-001"});
    let _ =
        wf.f.service
            .workflow_read(tok, Some(PROJECT), "task_context", &ctx_args)
            .await
            .unwrap();
    let m_ctx = measure_workflow(wf, "read_task_context", "reads", || async {
        let val =
            wf.f.service
                .workflow_read(tok, Some(PROJECT), "task_context", &ctx_args)
                .await
                .unwrap();
        StepOutcome {
            useful_results: 1,
            empty_claims: 0,
            app_result_bytes: serde_json::to_vec(&val).unwrap().len() as u64,
        }
    })
    .await;

    let m_browser = run_browser_tickets_read(wf).await;
    // Exercise a raw-argument canary search so sanitization proves raw args never leak.
    let canary_args = json!({"limit": 5, "text": CANARY_RAW_ARG});
    let _ =
        wf.f.service
            .read_project_resource(tok, Read::Tickets(Some(PROJECT)), &canary_args)
            .await
            .unwrap();
    vec![m_list, m_ctx, m_browser]
}

async fn run_browser_tickets_read(wf: &WorkloadFixture) -> WorkflowMeasurement {
    let key = CursorKey::new(1, [73; 32]);
    let selector = checklist_domain::browser_selector::encode(PROJECT).unwrap();
    let readiness: checklist_store_core::DraftReadiness = |_, _, _, _| Box::pin(async { Ok(true) });
    let query = ReadQuery::parse(ReadKind::Tickets, Some("limit=25")).unwrap();
    let breq = wf.browser_request();
    let make_spec = || BrowserReadSpec {
        path: ReadPath {
            kind: ReadKind::Tickets,
            project: Some(&selector),
            object: None,
            item: None,
        },
        query: &query,
        capability: BrowserCapability::TicketsRead,
        validator: None,
        draft_readiness: readiness,
    };
    let _ =
        wf.f.service
            .project_access()
            .browser_rich(breq.clone(), &key, make_spec())
            .await
            .unwrap();
    measure_workflow(wf, "read_browser_rich_tickets", "reads", || async {
        let out =
            wf.f.service
                .project_access()
                .browser_rich(breq.clone(), &key, make_spec())
                .await
                .unwrap();
        let (bytes, rows) = match &out.body {
            BrowserBody::Json(val) => {
                let b = serde_json::to_vec(val).unwrap().len() as u64;
                let r = val["data"]["tickets_page"]["units"]
                    .as_array()
                    .or_else(|| val["tickets_page"]["units"].as_array())
                    .map_or(0, Vec::len) as u64;
                assert!(r >= 20, "expected >=20 browser tickets, got {r}");
                (b, r)
            }
            BrowserBody::Text(text) => (text.len() as u64, 1),
        };
        StepOutcome {
            useful_results: rows,
            empty_claims: 0,
            app_result_bytes: bytes,
        }
    })
    .await
}

pub(crate) async fn run_claims(wf: &WorkloadFixture) -> Vec<WorkflowMeasurement> {
    let tok_a = &wf.agent_a.access_token;
    let tok_b = &wf.agent_b.access_token;
    let claim_args_1 = json!({
        "project_id": PROJECT, "task_id": "t-q-001",
        "expected_revision": 1, "phase": "implementation",
    });
    let m_prod = measure_workflow(wf, "claim_work_productive", "claims", || async {
        let (ok, bytes, detail) = submit_work_claim(wf, tok_a, &claim_args_1).await;
        assert!(ok, "productive work_claim must succeed: {detail}");
        StepOutcome {
            useful_results: 1,
            empty_claims: 0,
            app_result_bytes: bytes,
        }
    })
    .await;

    let m_contended = measure_workflow(wf, "claim_work_contended", "claims", || async {
        let (ok, bytes, detail) = submit_work_claim(wf, tok_b, &claim_args_1).await;
        assert!(!ok, "contended work_claim must refuse: {detail}");
        StepOutcome {
            useful_results: 0,
            empty_claims: 1,
            app_result_bytes: bytes,
        }
    })
    .await;

    let m_lock = run_claim_lock_wait_probe(wf, tok_b).await;
    vec![m_prod, m_contended, m_lock]
}

async fn run_claim_lock_wait_probe(wf: &WorkloadFixture, tok: &str) -> WorkflowMeasurement {
    let claim_args = json!({
        "project_id": PROJECT, "task_id": "t-q-002",
        "expected_revision": 1, "phase": "implementation",
    });
    measure_workflow(wf, "claim_work_lock_wait", "claims", || async {
        let holder_pool = wf.side_pool.clone();
        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
        let holder = tokio::spawn(async move {
            let mut tx = holder_pool.begin().await.unwrap();
            sqlx::query(
                "SELECT id FROM checklist.tickets WHERE project_id=$1 AND id='t-q-002' FOR UPDATE",
            )
            .bind(PROJECT)
            .execute(&mut *tx)
            .await
            .unwrap();
            let _ = locked_tx.send(());
            tokio::time::sleep(Duration::from_millis(80)).await;
            tx.commit().await.unwrap();
        });
        locked_rx.await.unwrap();
        let (ok, bytes, detail) = submit_work_claim(wf, tok, &claim_args).await;
        holder.await.unwrap();
        assert!(ok, "claim after brief lock release must succeed: {detail}");
        StepOutcome {
            useful_results: 1,
            empty_claims: 0,
            app_result_bytes: bytes,
        }
    })
    .await
}

async fn submit_work_claim(wf: &WorkloadFixture, tok: &str, args: &Value) -> (bool, u64, String) {
    let adm = wf.f.service.mint(tok, Audience::Agent).await.unwrap();
    let mutation = Mutation {
        command_id: &adm.command_id.to_string(),
        admission: Some(adm.proof()),
        signature: None,
    };
    let receipt =
        wf.f.service
            .write_workflow(tok, PROJECT, "work_claim", args, (mutation, None))
            .await
            .unwrap();
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(body)) => {
            let bytes = match body.split().0 {
                Some(val) => serde_json::to_vec(val).unwrap().len() as u64,
                None => 0,
            };
            (true, bytes, "ok".into())
        }
        ReceiptOutcome::Terminal(Terminal::Failure { code, body }) => {
            let body_bytes = body
                .as_ref()
                .and_then(|b| b.split().0)
                .map_or(0, |val| serde_json::to_vec(val).unwrap().len() as u64);
            (false, body_bytes + code.len() as u64, code)
        }
        other => panic!("unexpected work_claim outcome: {other:?}"),
    }
}

pub(crate) async fn run_change_feeds(wf: &WorkloadFixture) -> Vec<WorkflowMeasurement> {
    let key = CursorKey::new(1, [41; 32]);
    let auth = ActivityAuthority::new(wf.f.service.clone(), &wf.agent_a.access_token).unwrap();
    let q_init = ChangesQuery {
        project: Some(PROJECT),
        task: None,
        triage: None,
        scope: Some("my_work"),
        cursor: None,
        limit: Some(50),
    };
    let next_cursor = std::sync::Mutex::new(String::new());
    let m_init = measure_workflow(wf, "change_feed_initial", "change_feeds", || async {
        let page =
            wf.f.store
                .activity_changes(&auth, &key, q_init)
                .await
                .unwrap();
        let count = page["changes"].as_array().map_or(0, Vec::len) as u64;
        if let Some(c) = page["next_cursor"].as_str() {
            *next_cursor.lock().unwrap() = c.to_owned();
        }
        StepOutcome {
            useful_results: count.max(1),
            empty_claims: 0,
            app_result_bytes: serde_json::to_vec(&page).unwrap().len() as u64,
        }
    })
    .await;

    let cur = next_cursor.into_inner().unwrap();
    let q_steady = ChangesQuery {
        project: Some(PROJECT),
        task: None,
        triage: None,
        scope: Some("my_work"),
        cursor: (!cur.is_empty()).then_some(cur.as_str()),
        limit: Some(50),
    };
    let m_steady = measure_workflow(wf, "change_feed_steady_empty", "change_feeds", || async {
        let page =
            wf.f.store
                .activity_changes(&auth, &key, q_steady)
                .await
                .unwrap();
        let count = page["changes"].as_array().map_or(0, Vec::len) as u64;
        StepOutcome {
            useful_results: count,
            empty_claims: 0,
            app_result_bytes: serde_json::to_vec(&page).unwrap().len() as u64,
        }
    })
    .await;
    vec![m_init, m_steady]
}
