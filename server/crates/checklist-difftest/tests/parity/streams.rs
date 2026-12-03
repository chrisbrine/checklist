use crate::{
    assembly::{Assembly, binding, json_response, send, sign},
    identity_fixture::{Key, OTHER_PROJECT, PROJECT, RECOVERY_TEST_KEY},
};
use checklist_client::commands::{
    Error,
    events::{Event, Events, Start},
};
use checklist_domain::identity::{KeyPurpose, Origin};
use checklist_store::{
    Store,
    admission::AdmissionKey,
    base::RecoveryFence,
    identity::{IdentityService, RecoveryFinish},
};
use futures_util::StreamExt;
use reqwest::{Method, Response, StatusCode, Url, header};
use serde_json::json;
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{collections::BTreeSet, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use uuid::Uuid;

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
    let (key, machine) = server.machine(&capabilities).await;
    let worker = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "stream-scoped", &capabilities),
        )
        .await;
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
        let mut seen = Vec::new();
        let mut checkpoint = None;
        let ready = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match next(&mut stream).await {
                    Some(Event::Change { data, .. }) => {
                        assert!(checkpoint.is_none());
                        assert_eq!(data["project_id"], PROJECT);
                        assert!(data.get("sequence").is_none());
                        assert!(data.get("payload").is_none());
                        seen.push(uuid(&data));
                        assert!(seen.len() <= expected.len(), "replayed too many changes");
                    }
                    Some(Event::Checkpoint { cursor }) => {
                        assert_eq!(seen.len(), expected.len());
                        assert!(checkpoint.replace(cursor).is_none());
                    }
                    Some(Event::Ready { cursor }) => break cursor,
                    _ => panic!("replay ended before its frontier"),
                }
            }
        })
        .await
        .expect("paged replay deadline");
        assert_eq!(
            seen, expected,
            "replay omitted, duplicated or reordered changes"
        );
        assert_eq!(BTreeSet::from_iter(seen).len(), expected.len());
        assert_eq!(checkpoint.as_deref(), Some(ready.as_str()));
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
        let mut changes = 1;
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match next(&mut stream).await {
                    Some(Event::Change { .. }) => changes += 1,
                    Some(Event::Reset) => break,
                    _ => panic!("expired replay must reset before ready"),
                }
            }
        })
        .await
        .expect("expired stream reset deadline");
        assert!(changes < replay.len());
        assert!(next(&mut stream).await.is_none());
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
    let (key, machine) = server.machine(&caps).await;
    let agent = server
        .enroll(&machine, &key, &binding("worker", "stream-revoked", &caps))
        .await;
    let session = server.session(&agent);
    let mut stream = Events::connect(&session, Start::Current).await.unwrap();
    let cursor = match next(&mut stream).await {
        Some(Event::Ready { cursor }) => cursor,
        _ => panic!("stream did not establish authorized coverage"),
    };

    server.revoke(&agent, None).await;
    append(&server, 1, PROJECT).await;
    assert!(matches!(tokio::time::timeout(Duration::from_secs(20), stream.next()).await.unwrap(),
        Ok(None | Some(Event::Reset)) | Err(Error::Network)));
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
    let (key, machine) = server.machine(&caps).await;
    let agent = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "stream-grant-revoked", &caps),
        )
        .await;
    let session = server.session(&agent);
    let mut stream = Events::connect(&session, Start::Current).await.unwrap();
    let Some(Event::Ready { cursor }) = next(&mut stream).await else {
        panic!("stream did not establish authorized coverage");
    };
    server.revoke(&agent, Some(PROJECT)).await;
    append(&server, 1, PROJECT).await;
    assert!(matches!(tokio::time::timeout(Duration::from_secs(20), stream.next()).await.unwrap(),
        Ok(None | Some(Event::Reset)) | Err(Error::Network)));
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
    use checklist_store::{activity::CursorKey, identity::ActivityAuthority};

    let server = Assembly::start().await;
    let caps = ["project_list"];
    let (key, machine) = server.machine(&caps).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "stream-pending", &caps))
        .await;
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
        for (position, id) in expected.iter().enumerate() {
            let Some(Event::Change { data, .. }) = next(&mut stream).await else {
                panic!("{form:?} lost a committed change across event months");
            };
            assert_eq!(data["event_id"], id.as_str());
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
        assert!(matches!(next(&mut stream).await, Some(Event::Ready { .. })));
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
    const METHOD: &str = "message_send";
    const ROTATED_KEY: [u8; 32] = [54; 32];
    let mut source = Assembly::start().await;
    super::work::seed_project(&source).await;
    let ticket = super::work::queued_ticket(&source, "Primary switch control").await;
    let caps = [METHOD, "session_inbox"];
    let (key, machine) = source.machine(&caps).await;
    let recipient = source
        .enroll(
            &machine,
            &key,
            &binding("worker", "switch-recipient", &caps),
        )
        .await;
    let retained_args = json!({"task_id":ticket,"body":"Synthetic retained receipt"});
    let (_, retained) = crate::assembly::response_json(
        source
            .owner_command(METHOD, Some(PROJECT), &retained_args)
            .await,
        StatusCode::OK,
    )
    .await;
    let retained_id = Uuid::parse_str(retained["command_id"].as_str().unwrap()).unwrap();
    let (candidate, dsn) = clone_before_lost_reply(&source).await;
    let original = source.db.store.identity();
    let candidate_store =
        Store::for_verified_primary(candidate.clone(), original, AdmissionKey::new(&[53; 32]));
    let mut observer = OwnerEvents::connect(&source, Start::Current).await.unwrap();
    assert!(matches!(
        next(&mut observer).await,
        Some(Event::Ready { .. })
    ));

    let args = json!({"task_id":ticket,"body":"Synthetic lost reply",
        "recipient":{"kind":"session","session_id":recipient.issuer_id}});
    let owner = &source.db.owner;
    let intent = source.mint(owner).await;
    let envelope = source
        .owner_headers(METHOD, Some(PROJECT), &args, &intent)
        .await;
    let lost_reply = send(sign(
        source.command(METHOD, Some(PROJECT), &args, owner, &intent),
        owner,
        &envelope,
        &source.db.owner_key,
    ))
    .await;
    assert_eq!(lost_reply.status(), StatusCode::OK);
    drop(lost_reply);
    let lost_id = intent.id;
    let (published, published_message) = match next(&mut observer).await {
        Some(Event::Change { cursor, data }) => {
            assert_eq!(data["kind"], "message_saved");
            (cursor, data["entity_id"].as_str().unwrap().to_owned())
        }
        _ => panic!("another client did not receive the lost command's committed event"),
    };
    let (_, lost_receipt) = json_response(
        source.get(&format!("/v1/commands/{lost_id}"), owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(lost_receipt["data"]["id"], published_message);
    super::assert_deliveries(
        &source,
        &published_message,
        "queued",
        &[(&recipient, "recipient")],
    )
    .await;
    assert_unreserved(&candidate, lost_id).await;
    let published_seq: i64 = sqlx::query_scalar(
        "SELECT seq FROM checklist.events WHERE project_id=$1 AND entity_id=$2 AND kind='message_saved'",
    ).bind(PROJECT).bind(&published_message).fetch_one(&source.db.pool).await.unwrap();
    let candidate_event: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.events WHERE seq=$1 OR entity_id=$2)",
    )
    .bind(published_seq)
    .bind(&published_message)
    .fetch_one(&candidate)
    .await
    .unwrap();
    assert!(!candidate_event);

    // A plausible allocator head cannot prove continuity without the published event and receipt.
    sqlx::query("UPDATE checklist.installation SET event_head=$1")
        .bind(published_seq)
        .execute(&candidate)
        .await
        .unwrap();
    let refusal = source.db.store.reject_unproved_switch(&candidate).await;
    assert!(matches!(refusal, Err(error) if error.code() == "STORE_CONTINUITY_UNPROVED"));
    source.db.store.fence().await.unwrap();
    for pool in [&source.db.pool, &candidate] {
        let mode: String = sqlx::query_scalar("SELECT admission_mode FROM checklist.installation")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(mode, "fenced");
    }
    source.stop_http();
    drop(observer);
    let fence = RecoveryFence { previous: original };
    let new_incarnation = Uuid::new_v4();
    assert!(matches!(
        candidate_store.recover_fenced(&fence, new_incarnation, AdmissionKey::new(&[53; 32])).await,
        Err(error) if error.code() == "STORE_CONTINUITY_UNPROVED"
    ));
    let recovered = Arc::new(
        candidate_store
            .recover_fenced(&fence, new_incarnation, AdmissionKey::new(&ROTATED_KEY))
            .await
            .unwrap(),
    );
    recovered.allow_recovery_enrollment(&fence).await.unwrap();
    recovered.reopen_recovered(&fence).await.unwrap();
    let (identity, operator) = IdentityService::new(
        recovered.clone(),
        Origin::parse(&source.origin).unwrap(),
        RECOVERY_TEST_KEY,
        1,
    )
    .unwrap();
    let replacement = Key::new();
    let target = replacement.target("recovered-switch-owner", KeyPurpose::OwnerSigning);
    let mut challenge = identity
        .recovery_challenge(&operator, &target)
        .await
        .unwrap()
        .envelope;
    challenge.command_id = Uuid::new_v4();
    let enrolled = identity
        .recover_owner(
            &operator,
            RecoveryFinish {
                target,
                replacement_key: replacement.public(),
                challenge_id: challenge.challenge_id,
                command_id: challenge.command_id,
                recovery_signature: source.db.recovery_key.sign(&challenge),
                replacement_signature: replacement.sign(&challenge),
            },
        )
        .await
        .unwrap();
    let previous_owner = std::mem::replace(&mut source.db.owner, enrolled);
    source.db.pool = candidate;
    source.db.store = recovered;
    source.db.service = Arc::new(identity);
    source.db.operator = operator;
    source.db.owner_key = replacement;
    source
        .start_http_on_recovered_primary(dsn, &ROTATED_KEY)
        .await;
    let old_owner = send(source.get("/v1/workspace/bootstrap", &previous_owner)).await;
    let status = old_owner.status();
    assert!(matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));
    let (_, refused) = crate::assembly::response_json(old_owner, status).await;
    assert!(matches!(
        refused["error"]["code"].as_str(),
        Some("UNAUTHENTICATED" | "FORBIDDEN")
    ));
    for form in CursorForm::BOTH {
        let request = match form {
            CursorForm::Bootstrap => {
                source.get_query("/v1/events", &source.db.owner, &[("cursor", &published)])
            }
            CursorForm::Reconnect => source
                .get("/v1/events", &source.db.owner)
                .header("Last-Event-ID", &published),
        };
        let (_, reset) = json_response(
            request.header(header::ACCEPT, "text/event-stream"),
            StatusCode::CONFLICT,
        )
        .await;
        assert_eq!(reset["error"]["code"], "CURSOR_RESET", "{form:?}");
    }
    let fresh_cursor = bootstrap(&source).await;
    let mut new_stream = OwnerEvents::connect(&source, Start::Bootstrap(&fresh_cursor))
        .await
        .unwrap();
    assert!(matches!(
        next(&mut new_stream).await,
        Some(Event::Ready { .. })
    ));

    let owner = &source.db.owner;
    let (_, missing) = json_response(
        source.get(&format!("/v1/commands/{lost_id}"), owner),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(missing["error"]["code"], "NOT_FOUND");
    let wrong = source.mint(owner).await;
    let before = switch_counts(&source.db.pool).await;
    let mut refusal_metadata = Vec::new();
    for (attempt, proof) in [
        ("old incarnation", Some(intent.proof.as_str())),
        ("no proof", None),
        ("wrong command ID", Some(wrong.proof.as_str())),
    ] {
        let signature = source
            .owner_headers_for_id(METHOD, Some(PROJECT), &args, lost_id)
            .await;
        let (_, refused) = json_response(
            sign(
                source.command_with_proof(METHOD, Some(PROJECT), &args, owner, lost_id, proof),
                owner,
                &signature,
                &source.db.owner_key,
            ),
            StatusCode::CONFLICT,
        )
        .await;
        assert_eq!(
            refused["error"]["code"], "COMMAND_ADMISSION_REQUIRED",
            "{attempt}"
        );
        refusal_metadata.push((
            attempt,
            refused.get("command_id").cloned(),
            refused.get("command_outcome").cloned(),
        ));
    }
    assert_unreserved(&source.db.pool, lost_id).await;
    assert_eq!(
        switch_counts(&source.db.pool).await,
        before,
        "the lost command left no writes or dispatches"
    );

    let retained_proof = source
        .owner_headers_for_id(METHOD, Some(PROJECT), &retained_args, retained_id)
        .await;
    let (_, replay) = json_response(
        sign(
            source.command_with_proof(
                METHOD,
                Some(PROJECT),
                &retained_args,
                owner,
                retained_id,
                None,
            ),
            owner,
            &retained_proof,
            &source.db.owner_key,
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(replay["command_id"], retained["command_id"]);
    assert_eq!(replay["data"], retained["data"]);
    assert_eq!(
        switch_counts(&source.db.pool).await,
        before,
        "retained replay must not write again"
    );

    let (key, machine) = source
        .approve_machine("recovered-switch-machine", Some(PROJECT), &caps)
        .await;
    let mut binding = binding("worker", "recovered-switch-recipient", &caps);
    binding.workspace_id = format!("workspace-{PROJECT}");
    let recipient = source.enroll(&machine, &key, &binding).await;
    let args = json!({"task_id":ticket,"body":"Synthetic new intent after recovery",
        "recipient":{"kind":"session","session_id":recipient.issuer_id}});
    let fresh = source.mint(owner).await;
    let proof = source
        .owner_headers(METHOD, Some(PROJECT), &args, &fresh)
        .await;
    let call = || {
        sign(
            source.command(METHOD, Some(PROJECT), &args, owner, &fresh),
            owner,
            &proof,
            &source.db.owner_key,
        )
    };
    let before = switch_counts(&source.db.pool).await;
    let (_, first) = json_response(call(), StatusCode::OK).await;
    let (_, retry) = json_response(call(), StatusCode::OK).await;
    assert_eq!(first["command_id"], fresh.id.to_string());
    assert_eq!(first, retry);
    let id = first["data"]["id"].as_str().unwrap();
    super::assert_deliveries(&source, id, "queued", &[(&recipient, "recipient")]).await;
    let after = switch_counts(&source.db.pool).await;
    assert_eq!((after.0 - before.0, after.1 - before.1), (1, 1));
    assert_unreserved(&source.db.pool, lost_id).await;
    let expected = ["old incarnation", "no proof", "wrong command ID"]
        .map(|attempt| (attempt, Some(json!(lost_id)), Some(json!("unknown"))));
    assert_eq!(
        refusal_metadata, expected,
        "refusal must preserve the supplied unproved command ID and outcome"
    );
}

async fn assert_unreserved(pool: &PgPool, id: Uuid) {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.commands WHERE command_id=$1::uuid::text)
             OR EXISTS(SELECT FROM checklist.operations WHERE command_id=$1::uuid::text)
             OR EXISTS(SELECT FROM checklist.legacy_command_ids WHERE command_id=$1)",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!exists, "lost intent was reserved or dispatched");
}

async fn switch_counts(pool: &PgPool) -> (i64, i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.messages), (SELECT count(*) FROM checklist.deliveries),
                (SELECT count(*) FROM checklist.worker_jobs), (SELECT count(*) FROM checklist.delivery_effect_attempts),
                (SELECT count(*) FROM checklist.events)",
    ).fetch_one(pool).await.unwrap()
}

async fn clone_before_lost_reply(source: &Assembly) -> (PgPool, Url) {
    let tools = PathBuf::from(
        std::env::var_os("CHECKLIST_4B_PG_TOOLS").expect("disposable PostgreSQL tools"),
    );
    let mut dsn = Url::parse(&std::env::var("CHECKLIST_TEST_DATABASE_URL").unwrap()).unwrap();
    assert_eq!(dsn.host_str(), Some("127.0.0.1"));
    let target = format!("identity_switch_{}", Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {target}")))
        .execute(&source.db.pool)
        .await
        .unwrap();
    let origin: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&source.db.pool)
        .await
        .unwrap();
    let dump = source.directory.join("primary-before-lost-reply.pg");
    let port = dsn.port().unwrap().to_string();
    for (tool, database, options) in [
        (
            "pg_dump",
            origin.as_str(),
            &["--format=custom", "--file"][..],
        ),
        (
            "pg_restore",
            target.as_str(),
            &["--exit-on-error", "--single-transaction"][..],
        ),
    ] {
        let status = tokio::time::timeout(
            Duration::from_secs(25),
            tokio::process::Command::new(tools.join(tool))
                .env_clear()
                .args([
                    "--no-password",
                    "--host=127.0.0.1",
                    "--port",
                    &port,
                    "--username",
                    dsn.username(),
                    "--dbname",
                    database,
                ])
                .args(options)
                .arg(&dump)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(status.success(), "isolated {tool} failed");
    }
    dsn.set_path(&target);
    let candidate = PgPoolOptions::new()
        .max_connections(8)
        .connect(dsn.as_str())
        .await
        .unwrap();
    (candidate, dsn)
}

/// The Rust agent client refuses owner credentials. Use the signed app's
/// wire contract directly for the owner SSE cases.
pub(super) struct OwnerEvents {
    response: Response,
    buffer: Vec<u8>,
}

impl OwnerEvents {
    pub(super) async fn connect(server: &Assembly, start: Start<'_>) -> Result<Self, Error> {
        let owner = &server.db.owner;
        let request = match start {
            Start::Current => server.get("/v1/events", owner),
            Start::Bootstrap(cursor) => {
                server.get_query("/v1/events", owner, &[("cursor", cursor)])
            }
            Start::Resume(cursor) => server
                .get("/v1/events", owner)
                .header("Last-Event-ID", cursor),
        };
        let response = request
            .header(header::ACCEPT, "text/event-stream")
            .send()
            .await
            .map_err(|_| Error::Network)?;
        if !response.status().is_success() {
            return Err(Error::Http(response.status()));
        }
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/event-stream"
        );
        assert!(
            response
                .headers()
                .get(header::CONTENT_ENCODING)
                .is_none_or(|value| value == "identity")
        );
        assert_eq!(response.headers()["x-accel-buffering"], "no");
        Ok(Self {
            response,
            buffer: Vec::new(),
        })
    }

    pub(super) async fn next(&mut self) -> Result<Option<Event>, Error> {
        loop {
            if let Some(end) = self.buffer.windows(2).position(|bytes| bytes == b"\n\n") {
                let frame = std::str::from_utf8(&self.buffer[..end])
                    .map_err(|_| Error::Protocol("invalid SSE frame"))?;
                let event = parse_frame(frame)?;
                self.buffer.drain(..end + 2);
                if event.is_some() {
                    return Ok(event);
                }
                continue;
            }
            let Some(chunk) = self.response.chunk().await.map_err(|_| Error::Network)? else {
                return Ok(None);
            };
            if self.buffer.len() + chunk.len() > 512 * 1024 {
                return Err(Error::Protocol("oversized SSE frame"));
            }
            self.buffer.extend_from_slice(&chunk);
        }
    }
}

fn parse_frame(frame: &str) -> Result<Option<Event>, Error> {
    let field = |prefix| frame.lines().find_map(|line| line.strip_prefix(prefix));
    let cursor = || {
        field("id: ")
            .filter(|token| !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()))
            .map(str::to_owned)
            .ok_or(Error::Protocol("missing sealed event cursor"))
    };
    let data = || field("data: ").ok_or(Error::Protocol("missing event data"));
    match field("event: ") {
        Some("change") => Ok(Some(Event::Change {
            cursor: cursor()?,
            data: serde_json::from_str(data()?)
                .map_err(|_| Error::Protocol("invalid invalidation"))?,
        })),
        Some("ready") => {
            assert_eq!(data()?, "{}");
            Ok(Some(Event::Ready { cursor: cursor()? }))
        }
        Some("checkpoint") => Ok(Some(Event::Checkpoint { cursor: cursor()? })),
        Some("reset") => {
            assert!(field("id: ").is_none());
            Ok(Some(Event::Reset))
        }
        _ => Ok(None),
    }
}
