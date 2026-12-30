//! Emit actual persisted request events. End the first stream after its first
//! request and withhold the second request until a cursor-bearing reconnect.
use super::Fixture;
use axum::{
    body::Body,
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use checklist_store_events::{EventDraft, finish_transaction};
use futures_util::StreamExt;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::time::{Duration, sleep};
use uuid::Uuid;

static STARTED: AtomicBool = AtomicBool::new(false);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static RESUMED: AtomicBool = AtomicBool::new(false);

pub fn observe(uri: &axum::http::Uri, f: &Arc<Fixture>) {
    if !uri.path().ends_with("/v1/workspace")
        || !uri.query().is_some_and(|q| q.contains("limit=50"))
    {
        return;
    }
    if !STARTED.swap(true, Ordering::SeqCst) {
        tokio::spawn(publish(f.clone(), "answer"));
    }
}

pub async fn interrupt(State(f): State<Arc<Fixture>>, req: Request, next: Next) -> Response {
    let cursor = req.headers().contains_key("last-event-id");
    let res = next.run(req).await;
    eprintln!("stream {}", res.status());
    if !res.status().is_success() {
        return res;
    }
    if INTERRUPTED.load(Ordering::SeqCst) {
        if cursor && !RESUMED.swap(true, Ordering::SeqCst) {
            eprintln!("resumed native stream");
            tokio::spawn(publish(f, "cancel"));
        }
        return res;
    }
    let (parts, body) = res.into_parts();
    let stream = futures_util::stream::unfold(Some(body.into_data_stream()), |input| async move {
        let mut source = input?;
        let item = source.next().await?;
        let end = item
            .as_ref()
            .is_ok_and(|bytes| String::from_utf8_lossy(bytes).contains("human_request_created"));
        if end {
            INTERRUPTED.store(true, Ordering::SeqCst);
        }
        Some((item, (!end).then_some(source)))
    });
    Response::from_parts(parts, Body::from_stream(stream))
}

async fn publish(f: Arc<Fixture>, id: &'static str) {
    sleep(Duration::from_millis(550)).await;
    let mut tx = f.pool.begin().await.unwrap();
    let form = json!({"title":format!("Native inbox {id}"),"questions":[],"file_requests":[],"blocking":false});
    sqlx::query("INSERT INTO checklist.human_requests
        (project_id,id,revision,task_id,requester_kind,requester_label,form_revision,blocking,state,created_at,form)
        VALUES('desktop-smoke',$1,1,'ticket-one','system','Fixture',1,false,'pending',clock_timestamp(),$2)")
        .bind(id).bind(form).execute(&mut *tx).await.unwrap();
    let event = EventDraft {
        id: Uuid::new_v4(),
        project_id: Some("desktop-smoke".into()),
        entity_id: Some(id.into()),
        actor: "system".into(),
        kind: "human_request_created".into(),
        entity_kind: Some("request".into()),
        entity_revision: Some(1),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({"request_id":id,"task_id":"ticket-one","form_revision":1}),
    };
    finish_transaction(tx, vec![event], false).await.unwrap();
    eprintln!("published {id}");
}

pub async fn wakes(pool: &sqlx::PgPool) -> tokio::sync::watch::Receiver<()> {
    let mut listener = sqlx::postgres::PgListener::connect_with(pool)
        .await
        .unwrap();
    listener.listen("checklist_changes").await.unwrap();
    let (notify, wakes) = tokio::sync::watch::channel(());
    tokio::spawn(async move {
        while listener.recv().await.is_ok() {
            notify.send_replace(());
        }
    });
    wakes
}
