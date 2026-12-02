use crate::{
    harness::{Harness, Permit, fault, scope, success},
    identity_fixture::{OTHER_PROJECT, PROJECT, sign_command},
};
use checklist_store::{
    admission::{OperationState, ReceiptBody, ReceiptOutcome, Terminal},
    media_authoring::Method as A,
    media_decisions::Method as M,
};
use serde_json::{Value, json};
use uuid::Uuid;

pub async fn run(input: &Value) -> Value {
    let h = Harness::new().await;
    h.seed_type().await;
    crate::bulk::run(&h).await;
    let (round, item, mut trace) = publish_and_decide(&h, input).await;
    let canceled = h
        .author(
            A::RoundCancel,
            &json!({"round_id":round["id"],"reason":"Synthetic retirement",
        "expected_revision":h.header(&round["id"],false).await["revision"]}),
        )
        .await;
    delete_with_fence(&h, &canceled, &item, &mut trace).await;
    deletion_without_ticket_fences_a_preexisting_store_preview(&h).await;
    project_context_uses_the_signed_revision(&h).await;
    crate::captures::check(&h).await;
    crate::ordering::competing_writers(&h).await;
    trace
}

pub(super) fn publication(preview: &Value) -> Value {
    let round = &preview["round"];
    let rows = preview["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            json!({
                "item_id":row["item_id"],"expected_revision":row["expected_revision"],
                "target_id":row["target_id"],"review_basis_signature":row["review_basis_signature"]
            })
        })
        .collect::<Vec<_>>();
    json!({"round_id":round["id"],"expected_revision":round["revision"],
        "observed_context_token":round["observed_context_token"],"items":rows})
}

async fn publish_and_decide(h: &Harness, input: &Value) -> (Value, Value, Value) {
    let round = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Exact owner review"}),
        )
        .await;
    let item = h
        .author(
            A::ItemCreate,
            &json!({"round_id":round["id"],"title":"Take options","candidates":[
                {"slots":[{"slot_id":"text","text":input["text"][0]}]},
                {"slots":[{"slot_id":"text","text":input["text"][1]}]}
            ]}),
        )
        .await;
    let initial = publication(&h.preview(&round["id"]).await);
    assert_eq!(initial["items"].as_array().unwrap().len(), 1);
    h.decide(
        M::ContextApprove,
        &json!({"kind":"direction","body":input["instruction"],"round_id":round["id"],
        "item_ids":[item["id"]]}),
    )
    .await
    .unwrap();
    let attention = h.header(&round["id"], false).await;
    let still_pending = publication(&h.preview(&round["id"]).await);
    let mut trace = json!({});
    trace["unreconciled"] = json!(success(h.publish(&still_pending, false).await.0).unwrap_err());
    let reconciliation = h.decide(M::ContextReconcile,&json!({"round_id":round["id"],"expected_revision":attention["revision"],
        "action":"migrate","reason":"Use the exact inspected direction","attention_ids":attention["attention_ids"],
        "observed_context_token":attention["observed_context_token"]})).await.unwrap();
    assert_eq!(reconciliation["attention_ids"], json!([]));
    let ready = publication(&h.preview(&round["id"]).await);
    assert_ne!(
        initial["items"][0]["review_basis_signature"],
        ready["items"][0]["review_basis_signature"]
    );
    let mut stale = initial.clone();
    stale["expected_revision"] = ready["expected_revision"].clone();
    trace["stale_publication"] = json!(success(h.publish(&stale, false).await.0).unwrap_err());
    let mut unconfirmed_basis = ready.clone();
    unconfirmed_basis["items"][0]["review_basis_signature"] =
        initial["items"][0]["review_basis_signature"].clone();
    assert_eq!(
        success(h.publish(&unconfirmed_basis, false).await.0).unwrap_err(),
        "MEDIA_BASIS_CHANGED"
    );
    assert_eq!(h.header(&round["id"], false).await["state"], "draft");
    let mut worker = ready.clone();
    worker["observed_context_token"] =
        h.header(&round["id"], true).await["observed_context_token"].clone();
    trace["worker_publish"] = json!(success(h.publish(&worker, true).await.0).unwrap_err());
    let (discarded, command) = h.commit_publication(&ready, false).await;
    assert!(
        discarded.is_none(),
        "the worker committed without a terminal reply"
    );
    let published = success(h.publication_receipt(&command, false).await).unwrap();
    assert_eq!(
        published,
        success(h.publication_receipt(&command, false).await).unwrap()
    );
    let manifests: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records WHERE project_id=$1 AND round_id=$2
         AND family='media_round_manifest'",
    )
    .bind(PROJECT)
    .bind(round["id"].as_str())
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(manifests, 1);
    let read_item = || async {
        h.fixture
            .service
            .read_media(
                &h.fixture.owner.access_token,
                A::ItemGet,
                PROJECT,
                &json!({"round_id":round["id"],"item_id":item["id"]}),
            )
            .await
            .map_err(fault)
            .unwrap()
            .data
    };
    let current = read_item().await;
    assert_eq!(
        current["target"]["published_from_target_id"],
        ready["items"][0]["target_id"]
    );
    assert_eq!(
        current["target"]["review_basis_signature"],
        ready["items"][0]["review_basis_signature"]
    );
    let mut args = json!({"round_id":round["id"],"expected_revision":published["revision"],
        "observed_context_token":published["observed_context_token"],"manifest_id":published["manifest"]["id"],
        "manifest_digest":published["manifest"]["digest"],"disposition":"accepted",
        "items":[{"item_id":item["id"],"expected_revision":current["revision"],"target_id":current["target"]["id"],
            "review_basis_signature":current["target"]["review_basis_signature"],"winner_id":current["target"]["candidate_ids"][1]}]});
    let mut wrong = args.clone();
    wrong["items"][0]["target_id"] = ready["items"][0]["target_id"].clone();
    trace["changed_target"] = json!(h.decide(M::Decide, &wrong).await.unwrap_err());
    trace["worker_decision"] = json!(h.worker_command(M::Decide, &args).await.unwrap_err());
    let signed = sign_command(&h.fixture, M::Decide.name(), Some(PROJECT), &args).await;
    let wire = h.signed_http(M::Decide, &args, &signed).await.unwrap();
    let accepted = &wire["data"]["decisions"][0];
    trace["first_decision"] = accepted["disposition"].clone();
    assert_eq!(accepted["winner_id"], current["target"]["candidate_ids"][1]);
    assert_eq!(accepted["origin"], "human_ui");
    assert_eq!(
        h.signed_http(M::Decide, &args, &signed).await.unwrap(),
        wire
    );
    let separate_proofs: i64 = sqlx::query_scalar("SELECT count(DISTINCT challenge_id) FROM checklist.owner_proofs
        WHERE project_id=$1 AND ((command_id=$2 AND action='media_round_publish') OR (command_id=$3 AND action='media_decide'))")
        .bind(PROJECT).bind(command.parse::<Uuid>().unwrap()).bind(signed.mutation().command_id.parse::<Uuid>().unwrap())
        .fetch_one(&h.fixture.pool).await.unwrap();
    assert_eq!(separate_proofs, 2);
    let wrong_signature = sign_command(&h.fixture, M::Decide.name(), Some(PROJECT), &args).await;
    let mut tampered = args.clone();
    tampered["note"] = json!("Changed after signing");
    assert!(
        h.signed_http(M::Decide, &tampered, &wrong_signature)
            .await
            .is_err()
    );

    let display = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Historical comparison"}),
        )
        .await;
    let reference_item = h
        .author(
            A::ItemCreate,
            &json!({"round_id":display["id"],"title":"Comparison"}),
        )
        .await;
    let query = json!({"round_id":display["id"],"item_id":reference_item["id"],"expanded":true,
        "examples":{"enabled":true,"target_ids":[accepted["target_id"]]}});
    let approved = h.query(M::ApprovedExamples, &query, false).await.unwrap();
    assert_eq!(approved["examples"][0]["decision_id"], accepted["id"]);
    assert_eq!(approved["examples"][0]["grants_current_approval"], false);

    let list = h
        .query(
            M::DecisionList,
            &json!({"round_id":round["id"],"limit":1}),
            true,
        )
        .await
        .unwrap();
    assert_eq!(list["decisions"][0]["decision_id"], accepted["id"]);
    args["disposition"] = json!("changes_requested");
    args["items"][0]["expected_revision"] = read_item().await["revision"].clone();
    args["items"][0]
        .as_object_mut()
        .unwrap()
        .remove("winner_id");
    args["items"][0]["none_fit"] = json!(true);
    let changes = h.decide(M::Decide, &args).await.unwrap()["decisions"][0].clone();
    let later = h
        .query(
            M::DecisionList,
            &json!({"round_id":round["id"],"limit":1,"cursor":list["next_cursor"]}),
            true,
        )
        .await
        .unwrap();
    assert_eq!(later["decisions"][0]["decision_id"], changes["id"]);
    assert!(
        h.query(M::ApprovedExamples, &query, false).await.unwrap()["examples"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let mut follow = json!({"round_id":round["id"],"expected_revision":published["revision"],
        "observed_context_token":h.header(&round["id"],true).await["observed_context_token"],
        "manifest_id":published["manifest"]["id"],"manifest_digest":published["manifest"]["digest"],
        "items":[{"item_id":item["id"],"expected_revision":read_item().await["revision"],"decision_id":changes["id"]}],
        "reason":"Improve the same approved scope"});
    let links = success(h.worker_command(M::FollowUp, &follow).await.unwrap()).unwrap();
    trace["changes_follow_up"] = links["links"][0]["state"].clone();
    let reused = success(h.worker_command(M::FollowUp, &follow).await.unwrap()).unwrap();
    assert_eq!(reused["reused_link_ids"][0], links["links"][0]["id"]);
    follow["reason"] = json!("A different follow-up");
    assert_eq!(
        success(h.worker_command(M::FollowUp, &follow).await.unwrap()).unwrap_err(),
        "MEDIA_FOLLOW_UP_EXISTS"
    );
    follow.as_object_mut().unwrap().remove("reason");
    follow["observed_context_token"] = published["observed_context_token"].clone();
    trace["withdraw_linked"] = json!(h.decide(M::Withdraw, &follow).await.unwrap_err());
    let db = &h.fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'3gc-draft-status',1,'Queued','queued',1)",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,'3gc-rework-epic','ID-E1',1,'Synthetic rework')",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
    let preview = h
        .query(
            M::ReworkPreview,
            &json!({"round_id":round["id"],"epic_id":"3gc-rework-epic",
        "items":[{"item_id":item["id"]}]}),
            false,
        )
        .await
        .unwrap();
    let rework = json!({"round_id":round["id"],"expected_revision":preview["expected_revision"],
        "observed_context_token":preview["observed_context_token"],"manifest_id":preview["manifest_id"],
        "manifest_digest":preview["manifest_digest"],"epic_id":preview["epic_id"],"preview_digest":preview["preview_digest"],
        "items":[{"item_id":item["id"],"expected_revision":preview["items"][0]["expected_revision"],"decision_id":changes["id"]}]});
    let created = h.decide(M::ReworkCreate, &rework).await.unwrap();
    let key = created["created_task_ids"][0].as_str().unwrap();
    let draft: bool = sqlx::query_scalar(
        "SELECT readiness='draft' AND assigned_session_id IS NULL AND NOT assigned_owner
        FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(key)
    .fetch_one(db)
    .await
    .unwrap();
    assert!(draft);
    let replay = h.decide(M::ReworkCreate, &rework).await.unwrap();
    assert_eq!(replay["links"][0]["id"], created["links"][0]["id"]);
    assert_eq!(replay["created_task_ids"], json!([]));
    (round, current, trace)
}

async fn delete_with_fence(h: &Harness, round: &Value, item: &Value, trace: &mut Value) {
    let id = round["id"].as_str().unwrap();
    let target = item["target"]["id"].as_str().unwrap();
    let pool = &h.fixture.pool;
    let original = Uuid::new_v4();
    let reader = Uuid::new_v4();
    let object = sqlx::query("INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
        bucket,object_key,display_name,size,sha256,state,hold,created_at,updated_at)
        VALUES($1,$1,$2,'media',1,1,'fixture','projects/fixture/shared/3gc/v1/take.wav','take.wav',12,
            sha256('protected bytes'::bytea),'available',true,clock_timestamp(),clock_timestamp())")
        .bind(original).bind(PROJECT).execute(pool).await.unwrap();
    assert_eq!(object.rows_affected(), 1);
    sqlx::query("INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,active)
        VALUES($1,'media_item_target',$2,'original',$3,true)").bind(original).bind(target).bind(PROJECT)
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
        bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
        VALUES($1,$1,$2,'media',1,1,'fixture','projects/fixture/shared/3gc/v1/reader.wav','reader.wav',12,
            sha256('reader bytes'::bytea),'available',clock_timestamp(),clock_timestamp())")
        .bind(reader).bind(PROJECT).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,active)
        VALUES($1,'media_item_target',$2,'original',$3,true)").bind(reader).bind(target).bind(PROJECT)
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.storage_holds(id,project_id,object_id,kind,state,revision,expires_at,details) VALUES
        ('3gc-reader',$1,$2,'reader','active',1,clock_timestamp()+interval '5 minutes',jsonb_build_object('media_target_id',$3::text))")
        .bind(PROJECT).bind(reader).bind(target).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,title,purged) VALUES($1,$2,'ID-100',1,'Purged fixture ticket',true)")
        .bind(PROJECT).bind(id).execute(pool).await.unwrap();

    let prior_result = json!({"round_id":id,"limit":1});
    let current = h.query(M::DecisionList, &prior_result, true).await.unwrap();
    let cursor = current["next_cursor"].clone();
    let retained = sign_command(&h.fixture,M::RoundDelete.name(),Some(PROJECT),&json!({
        "round_id":id,"expected_revision":round["revision"].as_i64().unwrap()+9,"reason":"Stale prior terminal"
    })).await;
    let old_args = json!({"round_id":id,"expected_revision":round["revision"].as_i64().unwrap()+9,"reason":"Stale prior terminal"});
    let old = h
        .signed_http(M::RoundDelete, &old_args, &retained)
        .await
        .unwrap();
    let pending = h
        .start(
            serde_json::from_value(old["operation_id"].clone()).unwrap(),
            false,
        )
        .await;
    let prepared = h
        .service
        .prepare_deletion(pending.caller(), scope(), &pending.run)
        .await
        .unwrap();
    h.service
        .finish_deletion(
            pending.caller(),
            scope(),
            &pending.run,
            &pending.lease,
            &Permit,
            prepared,
        )
        .await
        .unwrap();
    assert_eq!(
        h.signed_http(M::RoundDelete, &old_args, &retained)
            .await
            .unwrap_err(),
        "REVISION_CONFLICT"
    );

    let args = json!({"round_id":id,"expected_revision":round["revision"],"reason":"Delete exact closed review"});
    let failed = sign_command(&h.fixture, M::RoundDelete.name(), Some(PROJECT), &args).await;
    let first = h.signed_http(M::RoundDelete, &args, &failed).await.unwrap();
    let pending = h
        .start(
            serde_json::from_value(first["operation_id"].clone()).unwrap(),
            false,
        )
        .await;
    let prepared = h
        .service
        .prepare_deletion(pending.caller(), scope(), &pending.run)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.media_records SET details=details || '{\"synthetic_same_revision\":true}'::jsonb WHERE id=$1")
        .bind(id).execute(pool).await.unwrap();
    h.service
        .finish_deletion(
            pending.caller(),
            scope(),
            &pending.run,
            &pending.lease,
            &Permit,
            prepared,
        )
        .await
        .unwrap();
    let op = h
        .fixture
        .store
        .operation_get(pending.caller(), scope(), pending.id, &Permit)
        .await
        .unwrap();
    let OperationState::Failed(Terminal::Failure {
        code,
        body: Some(ReceiptBody::Inline(details)),
    }) = op.state
    else {
        panic!("fence result: {op:?}");
    };
    trace["fence_conflict"] = json!(code);
    assert_eq!(details["record_id"], id);
    assert!(details["preparation_seconds"].as_f64().unwrap() >= 0.0);
    assert_eq!(
        h.signed_http(M::RoundDelete, &args, &failed)
            .await
            .unwrap_err(),
        "MEDIA_CONTEXT_CHANGED"
    );
    assert_eq!(h.header(&round["id"], false).await["state"], "canceled");
    let fresh = sign_command(&h.fixture, M::RoundDelete.name(), Some(PROJECT), &args).await;
    let accepted = h.signed_http(M::RoundDelete, &args, &fresh).await.unwrap();
    let pending = h
        .start(
            serde_json::from_value(accepted["operation_id"].clone()).unwrap(),
            false,
        )
        .await;
    let prepared = h
        .service
        .prepare_deletion(pending.caller(), scope(), &pending.run)
        .await
        .unwrap();
    h.service
        .finish_deletion(
            pending.caller(),
            scope(),
            &pending.run,
            &pending.lease,
            &Permit,
            prepared,
        )
        .await
        .unwrap();
    let wire = h.signed_http(M::RoundDelete, &args, &fresh).await.unwrap();
    let replay = h.signed_http(M::RoundDelete, &args, &fresh).await.unwrap();
    assert_eq!(wire, replay);
    let data = &wire["data"];
    assert_eq!(data["deleted"], true);
    let files = data["files"].as_array().unwrap();
    assert!(
        files
            .iter()
            .any(|file| file["reason"] == "reader_hold" && file["status"] == "held")
    );
    trace["keep_original"] = files
        .iter()
        .find(|file| file["reason"] == "keep_original")
        .unwrap()["status"]
        .clone();
    let job = data["byte_deletion_receipt_id"].as_str().unwrap();
    let mut blocked = pool.begin().await.unwrap();
    assert!(
        checklist_store::media_decisions::recheck_round_item(
            &mut blocked,
            PROJECT,
            job,
            reader,
            None
        )
        .await
        .is_err()
    );
    blocked.rollback().await.unwrap();
    sqlx::query("UPDATE checklist.storage_holds SET state='released' WHERE id='3gc-reader'")
        .execute(pool)
        .await
        .unwrap();
    let mut reopened = pool.begin().await.unwrap();
    let descriptor = checklist_store::media_decisions::recheck_round_item(
        &mut reopened,
        PROJECT,
        job,
        reader,
        None,
    )
    .await
    .unwrap();
    assert_eq!(descriptor.object_id, reader);
    assert!(descriptor.reason.is_none());
    reopened.rollback().await.unwrap();
    let observed = h
        .query(M::DeletionGet, &json!({"round_id":id}), true)
        .await
        .unwrap();
    assert_eq!(
        observed["byte_deletion_receipt_id"],
        data["byte_deletion_receipt_id"]
    );
    assert_eq!(observed["files"], data["files"]);
    assert!(
        h.service
            .read(
                &h.fixture.owner.access_token,
                M::DeletionGet,
                OTHER_PROJECT,
                &json!({"round_id":id})
            )
            .await
            .is_err()
    );
    trace["retired_command"] = json!(
        h.signed_http(M::RoundDelete, &old_args, &retained)
            .await
            .unwrap_err()
    );
    trace["round_absent"] = json!(
        h.query(
            M::DecisionList,
            &json!({"round_id":id,"cursor":cursor}),
            true
        )
        .await
        .unwrap_err()
    );
    let observed: (String, bool, bool) = sqlx::query_as("SELECT
        (SELECT state FROM checklist.objects WHERE id=$1),
        EXISTS(SELECT FROM checklist.tickets WHERE project_id=$2 AND id=$3),
        EXISTS(SELECT FROM checklist.events WHERE project_id=$2 AND kind='media_history_redacted' AND payload='{}')")
        .bind(original).bind(PROJECT).bind(id).fetch_one(pool).await.unwrap();
    assert_eq!(observed, ("available".into(), true, true));
    let receipt = h
        .fixture
        .service
        .owner_receipt(
            &h.fixture.owner.access_token,
            Some(PROJECT),
            fresh.mutation().command_id,
        )
        .await
        .unwrap();
    assert!(matches!(receipt.outcome, ReceiptOutcome::Operation(_)));
}

async fn deletion_without_ticket_fences_a_preexisting_store_preview(h: &Harness) {
    use checklist_store::media_intake::Method as Intake;
    let other = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Independent preview"}),
        )
        .await;
    let selected = json!({"round_id":other["id"],"sources":[{"object_id":Uuid::new_v4()}]});
    let signed = sign_command(&h.fixture, Intake::Preview.name(), Some(PROJECT), &selected).await;
    let receipt = h
        .intake
        .write(
            &h.fixture.owner.access_token,
            Intake::Preview,
            PROJECT,
            &selected,
            signed.mutation(),
        )
        .await
        .map_err(fault)
        .unwrap();
    let ReceiptOutcome::Operation(op) = receipt.outcome else {
        panic!("preview should be queued");
    };
    let preview = h.start(op.id, false).await;
    let db = &h.fixture.pool;
    let epochs = || async {
        sqlx::query_as::<_, (i64, i64, i64)>(
            "SELECT s.epoch,p.epoch,x.epoch FROM checklist.store_removal_fence s
            JOIN checklist.project_removal_fences p ON p.project_id=$1
            JOIN checklist.project_removal_fences x ON x.project_id=$2",
        )
        .bind(PROJECT)
        .bind(OTHER_PROJECT)
        .fetch_one(db)
        .await
        .unwrap()
    };
    let before = epochs().await;

    let round = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Round without a ticket"}),
        )
        .await;
    let round_id = round["id"].as_str().unwrap();
    let canceled = h
        .author(
            A::RoundCancel,
            &json!({"round_id":round_id,"reason":"Explicit retirement",
        "expected_revision":round["revision"]}),
        )
        .await;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM checklist.tickets WHERE id=$1)")
            .bind(round_id)
            .fetch_one(db)
            .await
            .unwrap();
    assert!(!exists);
    let args = json!({"round_id":round_id,"expected_revision":canceled["revision"],"reason":"No ticket shares this round ID"});
    let command = sign_command(&h.fixture, M::RoundDelete.name(), Some(PROJECT), &args).await;
    let accepted = h
        .signed_http(M::RoundDelete, &args, &command)
        .await
        .unwrap();
    let run = h
        .start(
            serde_json::from_value(accepted["operation_id"].clone()).unwrap(),
            false,
        )
        .await;
    let prepared = h
        .service
        .prepare_deletion(run.caller(), scope(), &run.run)
        .await
        .unwrap();
    let changed = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Unrelated intervening commit"}),
        )
        .await;
    h.service
        .finish_deletion(
            run.caller(),
            scope(),
            &run.run,
            &run.lease,
            &Permit,
            prepared,
        )
        .await
        .unwrap();
    let result = h
        .signed_http(M::RoundDelete, &args, &command)
        .await
        .unwrap();
    assert_eq!(result["data"]["deleted"], true);
    assert_eq!(result["data"]["files"], json!([]));
    assert_eq!(h.header(&changed["id"], false).await["state"], "draft");
    let after = epochs().await;
    assert_eq!(after, (before.0 + 1, before.1 + 1, before.2));
    let error = h
        .fixture
        .store
        .finish_operation(
            preview.caller(),
            scope(),
            &preview.run,
            &preview.lease,
            &Permit,
            async |_db| {
                panic!("selected-file result ran after its captured store epoch was retired")
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code(), "COMMAND_RESULT_EXPIRED");
}

async fn project_context_uses_the_signed_revision(h: &Harness) {
    let brief = "A synthetic project brief that needs exact owner approval.";
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.projects SET revision=revision+1,
        details=details || jsonb_build_object('brief',$2::text,'brief_revision',revision+1)
        WHERE id=$1 RETURNING revision::bigint",
    )
    .bind(PROJECT)
    .bind(brief)
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    let draft = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Project context approval"}),
        )
        .await;
    h.author(
        A::ItemCreate,
        &json!({"round_id":draft["id"],"title":"Ready literal",
        "candidates":[{"slots":[{"slot_id":"text","text":"Pinned brief"}]}]}),
    )
    .await;
    let first = publication(&h.preview(&draft["id"]).await);
    assert_eq!(
        success(h.publish(&first, false).await.0).unwrap_err(),
        "MEDIA_PROJECT_CONTEXT_REQUIRED"
    );
    assert_eq!(
        h.decide(
            M::ContextApprove,
            &json!({"kind":"project","expected_project_revision":revision-1})
        )
        .await
        .unwrap_err(),
        "REVISION_CONFLICT"
    );
    let exact = h
        .decide(
            M::ContextApprove,
            &json!({"kind":"project","expected_project_revision":revision}),
        )
        .await
        .unwrap();
    assert_eq!(exact["approved_context"]["brief"], brief);
    assert_eq!(exact["project_revision"], revision);
    let head = h.header(&draft["id"], false).await;
    h.decide(M::ContextReconcile,&json!({"round_id":draft["id"],"expected_revision":head["revision"],
        "observed_context_token":head["observed_context_token"],"attention_ids":head["attention_ids"],
        "action":"migrate","reason":"Approve this exact project scope for the Draft"})).await.unwrap();
    let final_preview = publication(&h.preview(&draft["id"]).await);
    assert_ne!(
        first["items"][0]["review_basis_signature"],
        final_preview["items"][0]["review_basis_signature"]
    );
    assert_eq!(
        success(h.publish(&final_preview, false).await.0).unwrap()["state"],
        "open"
    );
}
