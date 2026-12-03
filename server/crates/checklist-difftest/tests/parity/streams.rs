use super::communication::new_worker;
use crate::{
    assembly::{Assembly, binding, json_response, send, sign},
    identity_fixture::{Key, OTHER_PROJECT, PROJECT, RECOVERY_TEST_KEY},
};
use checklist_client::commands::{
    Error,
    events::{Event, Events, Start},
};
use checklist_domain::identity::{KeyPurpose, Origin};
use checklist_store_admission::promotion::RecoveryFence;
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_identity::RecoveryFinish;
use checklist_store_runtime::Store;
use checklist_store_runtime::identity::IdentityService;
use futures_util::StreamExt;
use reqwest::{Method, Response, StatusCode, Url, header};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{collections::BTreeSet, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use uuid::Uuid;

#[path = "streams/owner_events.rs"]
mod owner_events;
#[path = "streams/recovery.rs"]
mod recovery;

pub(super) use owner_events::OwnerEvents;

#[derive(Clone, Copy, Debug)]
enum CursorForm {
    Bootstrap,
    Reconnect,
}

impl CursorForm {
    const BOTH: [Self; 2] = [Self::Bootstrap, Self::Reconnect];

    fn start(self, cursor: &str) -> Start<'_> {
        match self {
            Self::Bootstrap => Start::Bootstrap(cursor),
            Self::Reconnect => Start::Resume(cursor),
        }
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled bootstrap and SSE"
)]
async fn empty_replay_sends_ready_then_live_changes_for_both_cursor_forms() {
    let server = Assembly::start().await;
    let unauthorized = send(
        server
            .request(Method::GET, "/v1/events")
            .header(header::ACCEPT, "text/event-stream"),
    )
    .await;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    assert!(
        !unauthorized
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|value| value.as_bytes().starts_with(b"text/event-stream"))
    );

    for form in CursorForm::BOTH {
        let cursor = bootstrap(&server).await;
        let mut stream = OwnerEvents::connect(&server, form.start(&cursor))
            .await
            .expect("start SSE from the workspace cursor");
        let ready = match next(&mut stream).await {
            Some(Event::Ready { cursor }) => cursor,
            _ => panic!("{form:?} did not emit ready for an empty replay"),
        };
        let resumed = OwnerEvents::connect(&server, Start::Resume(&ready)).await;
        assert!(resumed.is_ok(), "ready cursor can resume immediately");
        drop(resumed);
        let emitted = append(&server, 1, PROJECT).await;
        match next(&mut stream).await {
            Some(Event::Change { data, .. }) => {
                assert_eq!(uuid(&data), emitted[0]);
                assert_eq!(data["project_id"], PROJECT);
            }
            _ => panic!("{form:?} did not continue with the live change"),
        }
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled bootstrap and SSE"
)]
async fn replay_over_256_changes_and_withheld_tail_emits_one_frontier_for_each_cursor_form() {
    let server = Assembly::start().await;
    let capabilities = ["settings_read", "project_list", "history_list"];
    let worker = new_worker(&server, "stream-scoped", &capabilities).await;
    let session = server.session(&worker);

    let (_, reply) = json_response(
        server.get("/v1/workspace/bootstrap", &worker),
        StatusCode::OK,
    )
    .await;
    let mut current = Events::connect(&session, Start::Current).await.unwrap();
    let Some(Event::Ready { cursor }) = next(&mut current).await else {
        panic!("fresh connection did not establish a reconnect cursor");
    };
    drop(current);
    let expected = append(&server, 269, PROJECT).await;
    append(&server, 1, OTHER_PROJECT).await;
    let mut caught_up = Vec::new();
    for (form, cursor) in [
        (CursorForm::Bootstrap, bootstrap_cursor(&reply)),
        (CursorForm::Reconnect, cursor.as_str()),
    ] {
        let mut stream = Events::connect(&session, form.start(cursor))
            .await
            .expect("start paged replay");
        assert_paged_frontier(&mut stream, &expected).await;
        caught_up.push(stream);
    }
    let live = append(&server, 1, PROJECT).await;
    for mut stream in caught_up {
        match next(&mut stream).await {
            Some(Event::Change { data, .. }) => assert_eq!(uuid(&data), live[0]),
            _ => panic!("expected one ready and then a live change"),
        }
    }
}

async fn assert_paged_frontier(stream: &mut Events, expected: &[Uuid]) {
    let mut seen = Vec::new();
    let mut checkpoint = None;
    let ready = tokio::time::timeout(Duration::from_secs(20), async {
        read_paged_frontier(stream, expected.len(), &mut seen, &mut checkpoint).await
    })
    .await
    .expect("paged replay deadline");
    assert_eq!(
        seen, expected,
        "replay omitted, duplicated or reordered changes"
    );
    assert_eq!(BTreeSet::from_iter(seen).len(), expected.len());
    assert_eq!(checkpoint.as_deref(), Some(ready.as_str()));
}

async fn read_paged_frontier(
    stream: &mut Events,
    expected_count: usize,
    seen: &mut Vec<Uuid>,
    checkpoint: &mut Option<String>,
) -> String {
    loop {
        match next(stream).await {
            Some(Event::Change { data, .. }) => {
                assert!(checkpoint.is_none());
                assert_eq!(data["project_id"], PROJECT);
                assert!(data.get("sequence").is_none());
                assert!(data.get("payload").is_none());
                seen.push(uuid(&data));
                assert!(seen.len() <= expected_count, "replayed too many changes");
            }
            Some(Event::Checkpoint { cursor }) => {
                assert_eq!(seen.len(), expected_count);
                assert!(checkpoint.replace(cursor).is_none());
            }
            Some(Event::Ready { cursor }) => return cursor,
            _ => panic!("replay ended before its frontier"),
        }
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled bootstrap and SSE"
)]
async fn obsolete_window_refuses_both_cursor_forms_before_ready() {
    let server = Assembly::start().await;
    for form in CursorForm::BOTH {
        let cursor = bootstrap(&server).await;
        invalidate_window(&server).await;
        assert!(
            matches!(
                OwnerEvents::connect(&server, form.start(&cursor)).await,
                Err(Error::Http(StatusCode::CONFLICT))
            ),
            "{form:?} opened a stale SSE cursor"
        );
        let mut fresh = OwnerEvents::connect(&server, form.start(&bootstrap(&server).await))
            .await
            .expect("bootstrap new scope after reset");
        assert!(matches!(next(&mut fresh).await, Some(Event::Ready { .. })));
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled bootstrap and SSE"
)]
async fn window_changes_after_headers_emit_reset_without_ready_for_both_cursor_forms() {
    let server = Assembly::start().await;
    let cursor = bootstrap(&server).await;
    // The unread backlog exceeds the loopback write buffers for both readers.
    let replay = append(&server, 24_000, PROJECT).await;
    let mut readers = Vec::new();
    for form in CursorForm::BOTH {
        let mut stream = OwnerEvents::connect(&server, form.start(&cursor))
            .await
            .expect("open replay before expiring its window");
        match next(&mut stream).await {
            Some(Event::Change { data, .. }) => assert_eq!(uuid(&data), replay[0]),
            _ => panic!("stream did not start replaying"),
        }
        readers.push(stream);
    }
    invalidate_window(&server).await;
    for mut stream in readers {
        let changes =
            tokio::time::timeout(Duration::from_secs(20), read_expired_replay(&mut stream))
                .await
                .expect("expired stream reset deadline");
        assert!(changes < replay.len());
        assert!(next(&mut stream).await.is_none());
    }
}

async fn read_expired_replay(stream: &mut OwnerEvents) -> usize {
    let mut changes = 1;
    loop {
        match next(stream).await {
            Some(Event::Change { .. }) => changes += 1,
            Some(Event::Reset) => return changes,
            _ => panic!("expired replay must reset before ready"),
        }
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled event and issuer routes"
)]
async fn identical_issuer_stops_stream_and_cannot_reopen_after_revocation() {
    let server = Assembly::start().await;
    let caps = ["settings_read", "project_list", "history_list"];
    let agent = new_worker(&server, "stream-revoked", &caps).await;
    let session = server.session(&agent);
    let mut stream = Events::connect(&session, Start::Current).await.unwrap();
    let cursor = match next(&mut stream).await {
        Some(Event::Ready { cursor }) => cursor,
        _ => panic!("stream did not establish authorized coverage"),
    };

    server.revoke(&agent, None).await;
    append(&server, 1, PROJECT).await;
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(20), stream.next())
            .await
            .unwrap(),
        Ok(None | Some(Event::Reset)) | Err(Error::Network)
    ));
    assert!(matches!(
        Events::connect(&session, Start::Resume(&cursor)).await,
        Err(Error::Http(StatusCode::UNAUTHORIZED))
    ));
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled event and project grant routes"
)]
async fn project_grant_revocation_stops_visible_replay_for_the_same_issuer() {
    let server = Assembly::start().await;
    let caps = ["settings_read", "project_list", "history_list"];
    let agent = new_worker(&server, "stream-grant-revoked", &caps).await;
    let session = server.session(&agent);
    let mut stream = Events::connect(&session, Start::Current).await.unwrap();
    let Some(Event::Ready { cursor }) = next(&mut stream).await else {
        panic!("stream did not establish authorized coverage");
    };
    server.revoke(&agent, Some(PROJECT)).await;
    append(&server, 1, PROJECT).await;
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(20), stream.next())
            .await
            .unwrap(),
        Ok(None | Some(Event::Reset)) | Err(Error::Network)
    ));
    for form in CursorForm::BOTH {
        assert!(matches!(
            Events::connect(&session, form.start(&cursor)).await,
            Err(Error::Http(
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::CONFLICT
            ))
        ));
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires a disposable identity and event journal"
)]
async fn replay_rechecks_authority_before_the_prepared_body_is_polled() {
    use checklist_api::activity::Events;
    use checklist_store_activity::CursorKey;
    use checklist_store_runtime::identity::ActivityAuthority;

    let server = Assembly::start().await;
    let caps = ["project_list"];
    let worker = new_worker(&server, "stream-pending", &caps).await;
    let auth = || ActivityAuthority::new(server.db.service.clone(), &worker.access_token).unwrap();
    let cursor_key = CursorKey::new(1, [23; 32]);
    let (cursor, ()) = server
        .db
        .store
        .activity_bootstrap(&auth(), &cursor_key, async |_, _| Ok(()))
        .await
        .unwrap();
    append(&server, 200, PROJECT).await;
    sqlx::query(
        "UPDATE checklist.events SET entity_id=repeat('s',512)
        WHERE project_id=$1 AND kind='fixture-change'",
    )
    .bind(PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let (_wakes, receiver) = tokio::sync::watch::channel(());
    let events = Events::new(server.db.store.clone(), cursor_key, receiver);
    let response = events
        .response(auth(), &header::HeaderMap::new(), Some(&cursor))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    let response = events
        .response(auth(), &header::HeaderMap::new(), Some(&cursor))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut partial = response.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(5), partial.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(first.len() <= 96 * 1024);
    assert!(first.ends_with(b"\n\n"));
    let changes = std::str::from_utf8(&first)
        .unwrap()
        .matches("event: change\n")
        .count();
    assert!((1..200).contains(&changes));

    server.revoke(&worker, Some(PROJECT)).await;

    for stream in [&mut body, &mut partial] {
        let output = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap();
        assert!(
            output.is_none(),
            "revoked scope produced a prepared body frame"
        );
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled replay across durable event partitions"
)]
async fn replay_across_months_uses_sequence_and_preserves_nullable_change_fields() {
    let server = Assembly::start().await;
    let cursor = bootstrap(&server).await;
    server.db.store.prepare_event_window().await.unwrap();
    let expected: Vec<String> = sqlx::query_scalar(
        "WITH month AS (
            SELECT date_trunc('month', statement_timestamp(), 'UTC') AS boundary
         ), advance AS (
            UPDATE checklist.installation SET event_head=event_head+3 RETURNING event_head-3 AS prior
         ), staged AS (
            SELECT gen_random_uuid()::text AS id, prior + ordinal AS seq,
                   boundary + offset_at AS occurred_at, ordinal
            FROM advance CROSS JOIN month CROSS JOIN (VALUES
                (1, interval '-1 second'), (2, interval '1 second'), (3, interval '-2 seconds')
            ) AS sample(ordinal, offset_at)
         ), allocated AS (
            INSERT INTO checklist.event_ids (id,seq,occurred_at)
            SELECT id,seq,occurred_at FROM staged RETURNING id
         ), written AS (
            INSERT INTO checklist.events (seq,id,occurred_at,project_id,entity_id,actor,kind,entity_kind,entity_revision,visibility,payload)
            SELECT seq,staged.id,occurred_at,
                   CASE WHEN ordinal<>3 THEN $1 END, CASE WHEN ordinal<>3 THEN 'calendar-case' END,
                   'fixture-actor','calendar-change',CASE WHEN ordinal<>3 THEN 'task' END,
                   CASE WHEN ordinal<>3 THEN 1 END, CASE WHEN ordinal<>3 THEN 'project' ELSE 'installation' END,
                   '{}'::jsonb
            FROM staged JOIN allocated USING (id)
            RETURNING id,seq
         ) SELECT id FROM written ORDER BY seq",
    ).bind(PROJECT).fetch_all(&server.db.pool).await.unwrap();
    assert_eq!(expected.len(), 3);
    for form in CursorForm::BOTH {
        let mut stream = OwnerEvents::connect(&server, form.start(&cursor))
            .await
            .unwrap();
        assert_month_replay(&mut stream, &expected, form).await;
    }
}

async fn assert_month_replay(stream: &mut OwnerEvents, expected: &[String], form: CursorForm) {
    for (position, id) in expected.iter().enumerate() {
        let Some(Event::Change { data, .. }) = next(stream).await else {
            panic!("{form:?} lost a committed change across event months");
        };
        assert_eq!(data["event_id"], id.as_str());
        assert_month_fields(&data, position);
    }
    assert!(matches!(next(stream).await, Some(Event::Ready { .. })));
}

fn assert_month_fields(data: &Value, position: usize) {
    if position == 2 {
        for field in ["project_id", "entity_id", "entity_kind", "revision"] {
            assert!(
                data.get(field).is_some_and(serde_json::Value::is_null),
                "{field} must permit null"
            );
        }
    } else {
        assert_eq!(data["project_id"], PROJECT);
    }
}

async fn bootstrap(server: &Assembly) -> String {
    let (headers, reply) = json_response(
        server.get("/v1/workspace/bootstrap", &server.db.owner),
        StatusCode::OK,
    )
    .await;
    let cache = headers[header::CACHE_CONTROL].to_str().unwrap();
    assert!(
        cache
            .split(',')
            .any(|directive| directive.trim() == "no-store")
    );
    bootstrap_cursor(&reply).to_owned()
}

fn bootstrap_cursor(reply: &serde_json::Value) -> &str {
    let top = reply
        .get("event_cursor")
        .and_then(serde_json::Value::as_str);
    let data = reply["data"]["event_cursor"].as_str();
    if let (Some(top), Some(data)) = (top, data) {
        assert!(top == data, "conflicting workspace bootstrap cursors");
    }
    let token = top
        .or(data)
        .expect("workspace bootstrap has an event cursor");
    assert!(!token.is_empty());
    token
}

trait Frames {
    async fn next_frame(&mut self) -> Result<Option<Event>, Error>;
}

impl Frames for Events {
    async fn next_frame(&mut self) -> Result<Option<Event>, Error> {
        self.next().await
    }
}

impl Frames for OwnerEvents {
    async fn next_frame(&mut self) -> Result<Option<Event>, Error> {
        self.next().await
    }
}

async fn next(stream: &mut impl Frames) -> Option<Event> {
    tokio::time::timeout(Duration::from_secs(20), stream.next_frame())
        .await
        .expect("network SSE frame deadline")
        .expect("parse fixture SSE frame")
}

fn uuid(data: &serde_json::Value) -> Uuid {
    Uuid::parse_str(data["event_id"].as_str().expect("opaque event ID")).expect("new event UUID")
}

async fn invalidate_window(server: &Assembly) {
    sqlx::query("UPDATE checklist.installation SET event_window_epoch=event_window_epoch+1")
        .execute(&server.db.pool)
        .await
        .expect("advance the disposable event window");
}

// This builds the fixture backlog in the real transactional event journal.
// The two inserts and clock update commit together, as in the 3F fixture.
async fn append(server: &Assembly, count: i64, project: &str) -> Vec<Uuid> {
    seed_events(server, count, project, true).await
}

async fn seed_events(server: &Assembly, count: i64, project: &str, notify: bool) -> Vec<Uuid> {
    server
        .db
        .store
        .prepare_event_window()
        .await
        .expect("event month partitions");
    let mut tx = server.db.pool.begin().await.unwrap();
    let events: Vec<String> = sqlx::query_scalar(
        "WITH advance AS (
           UPDATE checklist.installation SET event_head=event_head+$1 RETURNING event_head-$1 AS prior
         ), allocated AS (
           INSERT INTO checklist.event_ids (id,seq,occurred_at)
           SELECT gen_random_uuid()::text, prior + ordinal, statement_timestamp()
           FROM advance CROSS JOIN generate_series(1,$1::bigint) AS ordinal
           RETURNING id,seq,occurred_at
         ), written AS (
           INSERT INTO checklist.events
           (seq,id,occurred_at,project_id,entity_id,actor,kind,entity_kind,entity_revision,visibility,payload)
           SELECT seq,id,occurred_at,$2,'fixture-stream-subject','fixture-actor','fixture-change','task',1,
                  'project','{\"synthetic_marker\":true}'::jsonb FROM allocated
           RETURNING seq,id
         )
         SELECT id FROM written ORDER BY seq",
    ).bind(count).bind(project).fetch_all(&mut *tx).await.expect("seed event replay");
    if notify {
        sqlx::query("SELECT pg_notify('checklist_changes', '')")
            .execute(&mut *tx)
            .await
            .expect("signal a committed event wake");
    }
    tx.commit().await.expect("commit synthetic event journal");
    let result: Vec<_> = events
        .iter()
        .map(|event| Uuid::parse_str(event).unwrap())
        .collect();
    assert_eq!(i64::try_from(result.len()).unwrap(), count);
    result
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled projection validators and SSE"
)]
async fn equal_revision_in_another_incarnation_cannot_reuse_etag_or_event_cursor() {
    let older = Assembly::start().await;
    let newer = Assembly::start().await;
    let route = format!("/v1/projects/{PROJECT}/policy");
    let (old_headers, before) =
        json_response(older.get(&route, &older.db.owner), StatusCode::OK).await;
    let (new_headers, after) = json_response(
        newer
            .get(&route, &newer.db.owner)
            .header(header::IF_NONE_MATCH, old_headers[header::ETAG].clone()),
        StatusCode::OK,
    )
    .await;
    assert_eq!(before["data"]["revision"], after["data"]["revision"]);
    assert_ne!(old_headers[header::ETAG], new_headers[header::ETAG]);
    let old = bootstrap(&older).await;
    for form in CursorForm::BOTH {
        assert!(
            matches!(
                OwnerEvents::connect(&newer, form.start(&old)).await,
                Err(Error::Http(StatusCode::CONFLICT))
            ),
            "{form:?} accepted another incarnation's cursor"
        );
    }
    let fresh = bootstrap(&newer).await;
    let mut stream = OwnerEvents::connect(&newer, Start::Bootstrap(&fresh))
        .await
        .expect("current store cursor");
    assert!(matches!(next(&mut stream).await, Some(Event::Ready { .. })));
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled PostgreSQL wake listener and SSE"
)]
async fn durable_catchup_after_listener_gap_uses_last_applied_position() {
    let server = Assembly::start().await;
    let mut stream = OwnerEvents::connect(&server, Start::Bootstrap(&bootstrap(&server).await))
        .await
        .unwrap();
    let ready = match next(&mut stream).await {
        Some(Event::Ready { cursor }) => cursor,
        _ => panic!("current frontier was not established"),
    };
    // Commit the same durable event rows without the best-effort wake.
    let emitted = seed_events(&server, 1, PROJECT, false).await;
    // The synthetic database has a single app listener. Closing only that
    // connection forces the same-primary reconnect path to rescan durability.
    let interrupted = sqlx::query_scalar::<_, bool>(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
         WHERE datname=current_database() AND pid<>pg_backend_pid()
         AND query LIKE 'LISTEN %' AND query LIKE '%checklist_changes%'",
    )
    .fetch_all(&server.db.pool)
    .await
    .expect("interrupt the disposable app listener");
    assert_eq!(interrupted, [true]);
    let recovered = match next(&mut stream).await {
        Some(Event::Change { cursor, data }) => {
            assert_eq!(uuid(&data), emitted[0]);
            cursor
        }
        _ => panic!("durable catch-up missed a committed event without NOTIFY"),
    };
    assert!(recovered != ready);
    let mut resumed = OwnerEvents::connect(&server, Start::Resume(&recovered))
        .await
        .unwrap();
    assert!(matches!(
        next(&mut resumed).await,
        Some(Event::Ready { .. })
    ));
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires isolated PostgreSQL primary switch and assembled HTTPS"
)]
async fn primary_switch_refuses_lost_admission_and_resets_published_watermark() {
    recovery::run().await;
}
