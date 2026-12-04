use super::super::communication_fixture::owner_project_json;
use super::*;
use crate::assembly::Admission;
use checklist_store_admission::promotion::{
    allow_recovery_enrollment, reject_unproved_switch, reopen_recovered,
};
use checklist_store_identity::Credentials;
use checklist_store_runtime::base::fixture::{primary, recover_fenced};
use checklist_store_runtime::identity::fixture::credentials;
use std::path::Path;

const METHOD: &str = "message_send";
const ROTATED_KEY: [u8; 32] = [54; 32];

struct PublishedNote {
    intent: Admission,
    args: Value,
    cursor: String,
    message: String,
}

type RefusalMetadata = (&'static str, Option<Value>, Option<Value>);
type SwitchCounts = (i64, i64, i64, i64, i64);

pub(super) async fn run() {
    let mut source = Assembly::start().await;
    super::super::tickets::seed_project(&source).await;
    let ticket = super::super::tickets::queued_ticket(&source, "Primary switch control").await;
    let caps = [METHOD, "session_inbox"];
    let recipient = new_worker(&source, "switch-recipient", &caps).await;
    let retained_args = json!({"task_id":ticket,"body":"Synthetic retained receipt"});
    let (retained, retained_id) = retain_note(&source, &retained_args).await;
    let (candidate, dsn) = clone_before_lost_reply(&source).await;
    let original = source.db.store.identity();
    let candidate_store =
        Store::for_verified_primary(candidate.clone(), original, AdmissionKey::new(&[53; 32]));
    let mut observer = OwnerEvents::connect(&source, Start::Current).await.unwrap();
    assert_ready(&mut observer).await;

    let lost = publish_lost_note(&source, &mut observer, &ticket, &recipient).await;
    assert_switch_fenced(&source, &candidate, lost.intent.id, &lost.message).await;
    source.stop_http();
    drop(observer);
    let previous_owner = recover_primary(
        &mut source,
        candidate_store,
        candidate,
        dsn,
        RecoveryFence { previous: original },
    )
    .await;
    let _new_stream = check_cursor_recovery(&source, &previous_owner, &lost.cursor).await;
    assert_recovered_receipts(
        &source,
        &lost,
        (&retained_args, retained_id, &retained),
        &ticket,
        &caps,
    )
    .await;
}

async fn assert_ready(stream: &mut OwnerEvents) {
    assert!(matches!(next(stream).await, Some(Event::Ready { .. })));
}

async fn assert_recovered_receipts(
    source: &Assembly,
    lost: &PublishedNote,
    (retained_args, retained_id, retained): (&Value, Uuid, &Value),
    ticket: &str,
    caps: &[&str],
) {
    let (before, refusal_metadata) = refuse_lost_note(source, &lost.intent, &lost.args).await;
    replay_retained_note(source, retained_args, retained_id, retained, before).await;
    send_after_recovery(source, ticket, caps, lost.intent.id).await;
    let lost_id = lost.intent.id;
    let expected = ["old incarnation", "no proof", "wrong command ID"]
        .map(|attempt| (attempt, Some(json!(lost_id)), Some(json!("unknown"))));
    assert_eq!(
        refusal_metadata, expected,
        "refusal must preserve the supplied unproved command ID and outcome"
    );
}

async fn retain_note(source: &Assembly, retained_args: &Value) -> (Value, Uuid) {
    let retained = owner_project_json(source, METHOD, retained_args, StatusCode::OK).await;
    let retained_id = Uuid::parse_str(retained["command_id"].as_str().unwrap()).unwrap();
    (retained, retained_id)
}

async fn publish_lost_note(
    source: &Assembly,
    observer: &mut OwnerEvents,
    ticket: &str,
    recipient: &Credentials,
) -> PublishedNote {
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
    let (published, published_message) = match next(observer).await {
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
    super::super::delivery::assert_deliveries(
        source,
        &published_message,
        "queued",
        &[(recipient, "recipient")],
    )
    .await;
    PublishedNote {
        intent,
        args,
        cursor: published,
        message: published_message,
    }
}

async fn assert_switch_fenced(
    source: &Assembly,
    candidate: &PgPool,
    lost_id: Uuid,
    published_message: &str,
) {
    assert_unreserved(candidate, lost_id).await;
    let published_seq: i64 = sqlx::query_scalar(
        "SELECT seq FROM checklist.events WHERE project_id=$1 AND entity_id=$2 AND kind='message_saved'",
    ).bind(PROJECT).bind(published_message).fetch_one(&source.db.pool).await.unwrap();
    let candidate_event: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.events WHERE seq=$1 OR entity_id=$2)",
    )
    .bind(published_seq)
    .bind(published_message)
    .fetch_one(candidate)
    .await
    .unwrap();
    assert!(!candidate_event);

    // A plausible allocator head cannot prove continuity without the published event and receipt.
    sqlx::query("UPDATE checklist.installation SET event_head=$1")
        .bind(published_seq)
        .execute(candidate)
        .await
        .unwrap();
    let refusal = reject_unproved_switch(primary(&source.db.store), candidate).await;
    assert!(matches!(refusal, Err(error) if error.code() == "STORE_CONTINUITY_UNPROVED"));
    source.db.store.fence().await.unwrap();
    for pool in [&source.db.pool, candidate] {
        let mode: String = sqlx::query_scalar("SELECT admission_mode FROM checklist.installation")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(mode, "fenced");
    }
}

async fn recover_primary(
    source: &mut Assembly,
    candidate_store: Store,
    candidate: PgPool,
    dsn: Url,
    fence: RecoveryFence,
) -> Credentials {
    let new_incarnation = Uuid::new_v4();
    assert!(matches!(
        recover_fenced(&candidate_store, &fence, new_incarnation, AdmissionKey::new(&[53; 32])).await,
        Err(error) if error.code() == "STORE_CONTINUITY_UNPROVED"
    ));
    let recovered = Arc::new(
        recover_fenced(
            &candidate_store,
            &fence,
            new_incarnation,
            AdmissionKey::new(&ROTATED_KEY),
        )
        .await
        .unwrap(),
    );
    allow_recovery_enrollment(primary(&recovered), &fence)
        .await
        .unwrap();
    reopen_recovered(primary(&recovered), &fence).await.unwrap();
    let (identity, operator) = IdentityService::new(
        recovered.clone(),
        Origin::parse(&source.origin).unwrap(),
        RECOVERY_TEST_KEY,
        1,
    )
    .unwrap();
    let replacement = Key::new();
    let target = replacement.target("recovered-switch-owner", KeyPurpose::OwnerSigning);
    let mut challenge = credentials(&identity)
        .recovery_challenge(&operator, &target)
        .await
        .unwrap()
        .envelope;
    challenge.command_id = Uuid::new_v4();
    let enrolled = credentials(&identity)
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
    previous_owner
}

async fn check_cursor_recovery(
    source: &Assembly,
    previous_owner: &Credentials,
    published: &str,
) -> OwnerEvents {
    assert_previous_owner_refused(source, previous_owner).await;
    for form in CursorForm::BOTH {
        let request = OwnerEvents::request(source, form.start(published));
        let (_, reset) = json_response(
            request.header(header::ACCEPT, "text/event-stream"),
            StatusCode::CONFLICT,
        )
        .await;
        assert_eq!(reset["error"]["code"], "CURSOR_RESET", "{form:?}");
    }
    let fresh_cursor = bootstrap(source).await;
    let mut new_stream = OwnerEvents::connect(source, Start::Bootstrap(&fresh_cursor))
        .await
        .unwrap();
    assert_ready(&mut new_stream).await;

    new_stream
}

async fn assert_previous_owner_refused(source: &Assembly, previous_owner: &Credentials) {
    let old_owner = send(source.get("/v1/workspace/bootstrap", previous_owner)).await;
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
}

async fn refuse_lost_note(
    source: &Assembly,
    lost: &Admission,
    args: &Value,
) -> (SwitchCounts, Vec<RefusalMetadata>) {
    let lost_id = lost.id;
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
        ("old incarnation", Some(lost.proof.as_str())),
        ("no proof", None),
        ("wrong command ID", Some(wrong.proof.as_str())),
    ] {
        let signature = source
            .owner_headers_for_id(METHOD, Some(PROJECT), args, lost_id)
            .await;
        let (_, refused) = json_response(
            sign(
                source.command_with_proof(METHOD, Some(PROJECT), args, owner, (lost_id, proof)),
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

    (before, refusal_metadata)
}

async fn replay_retained_note(
    source: &Assembly,
    retained_args: &Value,
    retained_id: Uuid,
    retained: &Value,
    before: SwitchCounts,
) {
    let owner = &source.db.owner;
    let retained_proof = source
        .owner_headers_for_id(METHOD, Some(PROJECT), retained_args, retained_id)
        .await;
    let (_, replay) = json_response(
        sign(
            source.command_with_proof(
                METHOD,
                Some(PROJECT),
                retained_args,
                owner,
                (retained_id, None),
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
}

async fn send_after_recovery(source: &Assembly, ticket: &str, caps: &[&str], lost_id: Uuid) {
    let owner = &source.db.owner;
    let (key, machine) = source
        .approve_machine("recovered-switch-machine", Some(PROJECT), caps)
        .await;
    let mut binding = binding("worker", "recovered-switch-recipient", caps);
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
    super::super::delivery::assert_deliveries(source, id, "queued", &[(&recipient, "recipient")])
        .await;
    let after = switch_counts(&source.db.pool).await;
    assert_eq!((after.0 - before.0, after.1 - before.1), (1, 1));
    assert_unreserved(&source.db.pool, lost_id).await;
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

async fn switch_counts(pool: &PgPool) -> SwitchCounts {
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
        run_clone_tool(&tools, &dump, &dsn, tool, database, options).await;
    }
    dsn.set_path(&target);
    let candidate = PgPoolOptions::new()
        .max_connections(8)
        .connect(dsn.as_str())
        .await
        .unwrap();
    (candidate, dsn)
}

async fn run_clone_tool(
    tools: &Path,
    dump: &Path,
    dsn: &Url,
    tool: &str,
    database: &str,
    options: &[&str],
) {
    let port = dsn.port().unwrap().to_string();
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
            .arg(dump)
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
