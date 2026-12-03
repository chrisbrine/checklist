use super::*;
use checklist_store_communication::messages::{self, append_protected};
use checklist_store_runtime::base::fixture::admission;

pub(crate) async fn routing() -> Value {
    let c = Case::new().await;
    let (ordinary, holder, orchestrator, explicit, invalid) = send_to_routes(&c).await;
    let (refused, protected) = check_protected_origin(&c).await;
    let pickup = deliver_saved_note_on_pickup(&c).await;
    check_protected_notices(&c).await;
    let (stale, stale_narrow) = send_to_stale_orchestration(&c).await;
    json!({"default":c.copies(&ordinary),"holder_only":c.copies(&holder),"orchestrator_only":c.copies(&orchestrator),
        "explicit":c.copies(&explicit),"exact_shape_refused":invalid=="INVALID_INPUT",
        "stale_omitted":stale["delivery_omissions"][0]["state"]=="not_delivered_binding_stale"
            && stale["delivery_omissions"][0]["recipient_session_id"]==c.sid(ORCHESTRATOR)
            && stale["delivery_omissions"][0]["id"].is_null(),
        "stale_narrow_refused":stale_narrow=="RECIPIENT_CHANGED","protected_narrow_refused":refused=="INVALID_INPUT",
        "protected":c.copies(&protected),"pickup_state":pickup["delivery_status"],"pickup_copies":c.copies(&pickup).len()})
}

struct TestExternalDelivery;

impl Authorize for TestExternalDelivery {
    async fn authorize(
        &self,
        _db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        assert!(matches!(
            caller,
            Caller::Issuer {
                kind: IssuerKind::Machine,
                ..
            }
        ));
        assert_eq!(scope.project(), Some(PROJECT));
        assert!(matches!(access, Access::ExternalDelivery));
        Ok(())
    }
}

async fn delivery_lease(c: &Case, delivery: &str) -> checklist_store_admission::queues::Lease {
    let mut db = c.fixture.pool.begin().await.unwrap();
    enqueue_job(
        &mut db,
        &Job {
            kind: "delivery",
            dedupe_key: delivery,
            project_id: Some(PROJECT),
            machine_id: Some(&c.machine.issuer_id),
            target_id: delivery,
            target_generation: Some(1),
        },
    )
    .await
    .unwrap();
    db.commit().await.unwrap();
    c.fixture
        .store
        .claim_jobs(
            &WorkerLane {
                kind: "delivery",
                machine_id: Some(&c.machine.issuer_id),
                owner: Uuid::new_v4(),
            },
            1,
        )
        .await
        .unwrap()
        .pop()
        .unwrap()
}

type StoredDelivery = (String, String, bool);

async fn stored_delivery(c: &Case, id: &str) -> StoredDelivery {
    sqlx::query_as(
        "SELECT state,external_outcome,acknowledged_at IS NOT NULL FROM checklist.deliveries
        WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id)
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap()
}

pub(crate) async fn receipts() -> Value {
    let c = Case::new().await;
    let recipient = json!({"kind":"session","session_id":c.sid(HOLDER)});
    let owner = c
        .owner_note(
            json!({"task_id":TASK,"body":"Please reply","recipient":recipient,
        "expected_recipient_generation":"1","expects_reply":true}),
        )
        .await;
    let delivery = id(&owner["deliveries"][0]);
    let (wrong, unknown, accepted) = check_external_delivery(&c, delivery).await;

    let (explicit, reused) = check_reply_constraints(&c, &owner).await;
    let stale = check_stale_reply_route(&c, recipient).await;
    let ack = c
        .worker(HOLDER, "message_ack", json!({"delivery_id":delivery}))
        .await
        .unwrap();
    json!({"queued":owner["delivery_status"],"wrong_recipient_refused":wrong=="FORBIDDEN",
        "unknown_still_queued":unknown==("queued".into(),"unknown".into(),false),
        "accepted_still_queued":accepted==("queued".into(),"delivered".into(),false),
        "owner_reply_explicit_refused":explicit=="INVALID_INPUT","owner_reply_consumed":reused=="FORBIDDEN",
        "old_participant_refused":stale=="FORBIDDEN","acknowledged":ack["state"]})
}

pub(crate) async fn requests() -> Value {
    let c = Case::new().await;
    let request = c.new_request("Owner response", "What should happen?").await;
    let answer = json!({"request_id":id(&request),"expected_revision":request["revision"],"response":"answered",
        "explanation":"Inspection still pending","answers":[{"question_id":"owner-choice","text":"Continue"},
        {"question_id":"evidence","result":"not_checked"}]});
    let forged = c
        .worker(OTHER, "human_request_answer", answer.clone())
        .await
        .unwrap_err();
    let partial = c
        .owner(Some(PROJECT), "human_request_answer", answer)
        .await
        .unwrap();
    let complete=c.owner(Some(PROJECT),"human_request_answer",json!({"request_id":id(&request),
        "expected_revision":partial["revision"],"response":"answered","answers":[{"question_id":"owner-choice","text":"Continue"},
        {"question_id":"evidence","result":"passed"}]})).await.unwrap();
    let create = json!({"task_id":TASK,"title":"Another request","questions":[{"id":"owner-choice","prompt":"What should happen?"}]});
    let repeat = c
        .worker(OTHER, "human_request_create", create.clone())
        .await
        .unwrap_err();
    let mut supersede = create;
    supersede["supersedes_answer_id"] = complete["responses"][1]["id"].clone();
    supersede["supersede_reason"] = json!("New circumstances");
    let superseded = c
        .worker(OTHER, "human_request_create", supersede)
        .await
        .unwrap();
    json!({"state_after_partial":partial["state"],"partial_complete":partial["responses"][0]["complete"],
      "partial_origin":partial["responses"][0]["origin"],"partial_recipients":c.copies(&partial["message"]),
      "final_state":complete["state"],"final_complete":complete["responses"][1]["complete"],
      "worker_answer_refused":matches!(forged.as_str(),"FORBIDDEN"|"HUMAN_CHANNEL_REQUIRED"),
      "covered_refused":repeat=="COVERED_BY_EARLIER_ANSWER","superseded_allowed":superseded["state"]=="pending"})
}

async fn send_to_routes(c: &Case) -> (Value, Value, Value, Value, String) {
    let ordinary = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Current handlers"}),
        )
        .await
        .unwrap();
    let holder = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Holder","audience":"holder"}),
        )
        .await
        .unwrap();
    let orchestrator = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Coordinator","audience":"orchestrator"}),
        )
        .await
        .unwrap();
    let explicit = c
        .worker(
            HOLDER,
            "message_send",
            json!({"task_id":TASK,"body":"One target",
        "recipient":{"kind":"session","session_id":c.sid(OTHER)}}),
        )
        .await
        .unwrap();
    let invalid = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Bad target",
        "recipient":{"kind":"session","session_id":c.sid(HOLDER),"generation":"1"}}),
        )
        .await
        .unwrap_err();
    (ordinary, holder, orchestrator, explicit, invalid)
}

async fn check_protected_origin(c: &Case) -> (String, Value) {
    let refused = c
        .owner(
            Some(PROJECT),
            "message_send",
            json!({"task_id":TASK,"body":"Protected",
        "requires_action":true,"audience":"holder"}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        c.worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"A quoted owner direction",
        "requires_action":true})
        )
        .await
        .unwrap_err(),
        "HUMAN_CHANNEL_REQUIRED"
    );
    let protected = c
        .owner_note(json!({"task_id":TASK,"body":"Owner direction","requires_action":true}))
        .await;
    assert_eq!(protected["origin"], "human_ui");
    (refused, protected)
}

async fn deliver_saved_note_on_pickup(c: &Case) -> Value {
    let pickup = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":FREE,"body":"Pending"}),
        )
        .await
        .unwrap();
    assert_eq!(pickup["pickup_pending"], true);
    let mut db = c.fixture.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
        VALUES($1,'pickup-member',1,'triage',$2,clock_timestamp())")
        .bind(PROJECT).bind(FREE).execute(&mut *db).await.unwrap();
    let picked = messages::pickup(&mut db, PROJECT, None, Some("triage"), c.sid(ORCHESTRATOR))
        .await
        .unwrap()
        .outcome;
    assert_eq!(
        picked["saved_notes_delivered"][0]["message_id"],
        id(&pickup)
    );
    let recheck = messages::pickup(&mut db, PROJECT, None, Some("triage"), c.sid(ORCHESTRATOR))
        .await
        .unwrap()
        .outcome;
    assert_eq!(recheck["saved_notes_delivered"], json!([]));
    db.commit().await.unwrap();

    pickup
}

async fn check_protected_notices(c: &Case) {
    for kind in [
        checklist_domain::communication::ProtectedNotice::Verdict,
        checklist_domain::communication::ProtectedNotice::Takeover,
        checklist_domain::communication::ProtectedNotice::Handoff,
        checklist_domain::communication::ProtectedNotice::WorkHealth,
    ] {
        let mut db = c.fixture.pool.begin().await.unwrap();
        let work = append_protected(
            &mut db,
            communication::ProtectedMessage {
                project: PROJECT,
                task: TASK,
                body: "Protected transition",
                kind,
            },
        )
        .await
        .unwrap();
        assert_eq!(c.copies(&work.outcome), ["holder", "orchestrator"]);
        db.commit().await.unwrap();
    }
}

async fn send_to_stale_orchestration(c: &Case) -> (Value, String) {
    sqlx::query(
        "UPDATE checklist.triage_orchestrations SET authorization_generation=2 WHERE project_id=$1",
    )
    .bind(PROJECT)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    let stale = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Stale orchestration"}),
        )
        .await
        .unwrap();
    let stale_narrow = c
        .worker(
            OTHER,
            "message_send",
            json!({"task_id":TASK,"body":"Stale selection","audience":"orchestrator"}),
        )
        .await
        .unwrap_err();
    assert_eq!(c.copies(&stale), ["holder"]);
    (stale, stale_narrow)
}

async fn check_external_delivery(
    c: &Case,
    delivery: &str,
) -> (String, StoredDelivery, StoredDelivery) {
    let (principal,generation,authority_epoch,grant_generation): (String,i64,i64,i64) = sqlx::query_as(
        "SELECT i.principal::text,i.generation::bigint,v.authority_epoch::bigint,g.generation::bigint
         FROM checklist.issuer_bindings i JOIN checklist.project_grants g ON g.issuer_id=i.id
         CROSS JOIN checklist.installation v WHERE i.id=$1 AND g.project_id=$2",
    ).bind(&c.machine.issuer_id).bind(PROJECT).fetch_one(&c.fixture.pool).await.unwrap();
    let caller = Caller::Issuer {
        principal: &principal,
        id: &c.machine.issuer_id,
        kind: IssuerKind::Machine,
        generation,
        authority_epoch,
    };
    let scope = Scope::Project {
        id: PROJECT,
        grant_generation,
    };

    let wrong = c
        .worker(ORCHESTRATOR, "message_ack", json!({"delivery_id":delivery}))
        .await
        .unwrap_err();
    let lease = delivery_lease(c, delivery).await;
    let first = admission(&c.fixture.store)
        .admit_delivery(caller, scope, &lease, &TestExternalDelivery)
        .await
        .unwrap();
    assert_eq!(first.recipient(), c.sid(HOLDER));
    let unknown = stored_delivery(c, delivery).await;
    let recovered_intent: Uuid=sqlx::query_scalar("SELECT intent_id FROM checklist.delivery_effect_attempts WHERE project_id=$1 AND delivery_id=$2")
        .bind(PROJECT).bind(delivery).fetch_one(&c.fixture.pool).await.unwrap();
    assert_eq!(recovered_intent, first.intent_id());
    assert!(matches!(
        admission(&c.fixture.store)
            .admit_delivery(caller, scope, &lease, &TestExternalDelivery)
            .await,
        Err(Error::EffectRequiresReconciliation)
    ));
    admission(&c.fixture.store)
        .record_delivery_result(
            (caller, scope),
            &lease,
            first,
            DeliveryDisposition::Delivered {
                provider_effect_id: "synthetic-provider-receipt",
            },
            &TestExternalDelivery,
        )
        .await
        .unwrap();
    let accepted = stored_delivery(c, delivery).await;

    (wrong, unknown, accepted)
}

async fn check_reply_constraints(c: &Case, owner: &Value) -> (String, String) {
    let explicit = c
        .worker(
            HOLDER,
            "message_send",
            json!({"task_id":TASK,"body":"Invalid reply","reply_to":id(owner),
        "recipient":{"kind":"session","session_id":c.sid(OTHER)}}),
        )
        .await
        .unwrap_err();
    c.worker(
        HOLDER,
        "message_send",
        json!({"task_id":TASK,"body":"Valid reply","reply_to":id(owner)}),
    )
    .await
    .unwrap();
    let reused = c
        .worker(
            HOLDER,
            "message_send",
            json!({"task_id":TASK,"body":"Another reply","reply_to":id(owner)}),
        )
        .await
        .unwrap_err();
    (explicit, reused)
}

async fn check_stale_reply_route(c: &Case, recipient: Value) -> String {
    let direct = c
        .worker(
            OTHER,
            "message_send",
            json!({"body":"Project message","recipient":recipient,"expects_reply":true}),
        )
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.messages SET details=jsonb_set(details,'{reply_recipient_authorization_generation}','\"2\"')
        WHERE project_id=$1 AND id=$2").bind(PROJECT).bind(id(&direct)).execute(&c.fixture.pool).await.unwrap();
    c.worker(
        HOLDER,
        "message_send",
        json!({"body":"Stale route","reply_to":id(&direct),
        "recipient":{"kind":"session","session_id":c.sid(OTHER)}}),
    )
    .await
    .unwrap_err()
}
