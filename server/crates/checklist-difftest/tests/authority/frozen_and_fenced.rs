use super::*;
use checklist_store_authority::{prepare, prepare_frozen_batch};

pub(crate) async fn frozen() {
    let c = Case::new().await;
    let (digest, root) = seed_frozen_batch(&c).await;
    let attempts = claim_frozen_batch(&c, &digest, &root).await;
    let [first, second] = attempts.as_slice() else {
        panic!("two original members")
    };
    assert_eq!(denied(c.command(1,PROJECT,"work_takeover",
        json!({"task_id":"frozen-two","expected_revision":2,"reason":"transfer remains exact"}),
        Some(&c.proof(1,"/shared/frozen","/shared/frozen"))).await),"SCOPE_CONFLICT");
    let mut expand = holder(second);
    expand["file_scopes"] = json!([{"path":ROOT,"access":"write"}]);
    assert_eq!(
        denied(
            c.command(
                0,
                PROJECT,
                "work_scope_adjust",
                expand,
                Some(&c.proof(0, ROOT, ROOT))
            )
            .await
        ),
        "SCOPE_CONFLICT"
    );
    let mut release = holder(first);
    release["reason"] = json!("one member done");
    c.command(0, PROJECT, "work_release", release, None)
        .await
        .unwrap();
    assert_eq!(
        denied(c.claim(0, PROJECT, "outsider", Some(&root)).await),
        "SCOPE_CONFLICT"
    );
}

pub(crate) async fn replay_and_fenced() {
    let c = Case::new().await;
    c.ticket(PROJECT, "replay", false, false).await;
    c.ticket(PROJECT, "fenced", false, false).await;
    check_claim_token_replay(&c).await;
    check_fenced_recovery(&c).await;
}

pub(crate) async fn remap_and_owner() {
    let c = Case::new().await;
    check_status_remap_during_claim(&c).await;
    check_signed_owner_claim(&c).await;
}

async fn seed_frozen_batch(c: &Case) -> (String, VerifiedFiles) {
    for task in ["frozen-one", "frozen-two", "outsider"] {
        c.ticket(PROJECT, task, false, false).await;
    }
    let digest: String = sqlx::query_scalar(
        "INSERT INTO checklist.batches(project_id,id,revision,phase,policy_revision,digest,details)
      VALUES($1,'frozen',1,'implementation',1,sha256('batch'),'{}') RETURNING encode(digest,'hex')",
    )
    .bind(PROJECT)
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap();
    let root = c.proof(0, "/shared/frozen", "/shared/frozen");
    for (i, task) in [(0, "frozen-one"), (1, "frozen-two")] {
        sqlx::query("INSERT INTO checklist.batch_members(project_id,batch_id,ordinal,task_id,expected_revision,snapshot)
          VALUES($1,'frozen',$2,$3,1,$4)").bind(PROJECT).bind(i).bind(task)
          .bind(json!({"file_scopes":root.files()})).execute(&c.fixture.pool).await.unwrap();
    }
    sqlx::query("INSERT INTO checklist.workflow_records(id,project_id,family,revision,parent_id,details)
        VALUES('dispatch',$1,'batch_claim',1,'frozen',$2)").bind(PROJECT)
        .bind(json!({"batch_digest":digest,"attempt_ids":{"frozen-one":"first-original","frozen-two":"second-original"}}))
        .execute(&c.fixture.pool).await.unwrap();
    (digest, root)
}

async fn claim_frozen_batch(c: &Case, digest: &str, root: &VerifiedFiles) -> Vec<Value> {
    let first = claim_args("frozen-one");
    let second = claim_args("frozen-two");
    let mut db = c.fixture.pool.begin().await.unwrap();
    let inputs = [(&first, Some(root)), (&second, Some(root))];
    let prepared = prepare_frozen_batch(&mut db, PROJECT, &inputs)
        .await
        .unwrap();
    let mut attempts = Vec::new();
    for (((args, proof), prepared), attempt) in inputs
        .into_iter()
        .zip(prepared.iter())
        .zip(["first-original", "second-original"])
    {
        // The runtime has no frozen-claim entry; review batches call the
        // authority crate directly.
        let actor = checklist_store_authority::Subject::Agent {
            session: c.session(0),
            principal: c.session(0),
            generation: c.agents[0].session.issuer_generation.parse().unwrap(),
        };
        attempts.push(
            checklist_store_authority::apply_frozen_claim(
                &mut db,
                prepared,
                args,
                actor,
                proof,
                &FrozenClaim {
                    batch: "frozen",
                    digest,
                    attempt,
                },
            )
            .await
            .unwrap()
            .outcome,
        );
    }
    db.commit().await.unwrap();
    attempts
}

async fn check_claim_token_replay(c: &Case) {
    let active = c.claim(0, PROJECT, "replay", None).await.unwrap();
    let mut receipt = active.clone();
    let raw = checklist_api::authority::take_claim_token(&mut receipt).unwrap();
    assert!(receipt.get("claim_token").is_none());
    let generation = c.agents[0].session.issuer_generation.parse().unwrap();
    let exact = Subject::Agent {
        session: c.session(0),
        principal: c.session(0),
        generation,
    };
    let wrong = Subject::Agent {
        session: c.session(1),
        principal: c.session(1),
        generation,
    };
    let mut db = c.fixture.pool.begin().await.unwrap();
    checklist_store_core::lock_project_work(&mut db, PROJECT)
        .await
        .unwrap();
    assert!(
        authority::rotate_replayed_claim(&mut db, PROJECT, id(&active), &wrong)
            .await
            .unwrap()
            .is_none()
    );
    let rotated = authority::rotate_replayed_claim(&mut db, PROJECT, id(&active), &exact)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(raw, rotated);
    db.commit().await.unwrap();
    let mut update = holder(&active);
    update["progress"] = json!("Recovered claim");
    assert_eq!(
        denied(
            c.command(0, PROJECT, "work_checkpoint", update.clone(), None)
                .await
        ),
        "STALE_CLAIM"
    );
    update["claim_token"] = json!(rotated);
    assert!(
        c.command(0, PROJECT, "work_checkpoint", update, None)
            .await
            .is_ok()
    );
}

async fn check_fenced_recovery(c: &Case) {
    let fenced = c
        .claim(
            1,
            PROJECT,
            "fenced",
            Some(&c.proof(1, "/shared/fenced", "/shared/fenced")),
        )
        .await
        .unwrap();
    sqlx::query(
        "UPDATE checklist.attempts SET authority_incarnation=NULL WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id(&fenced))
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    let recovery = json!({"task_id":"fenced","attempt_id":id(&fenced),"expected_revision":2,
       "action":"confirm_stopped_revoke","reason":"Verified stop and file state",
       "observation_refs":["verified-stop"],"file_state_refs":["inspected"]});
    assert_eq!(
        denied(
            c.command(1, PROJECT, "work_recover", recovery.clone(), None)
                .await
        ),
        "FILE_ACCESS_REQUIRED"
    );
    assert_eq!(c.history(&fenced).await["state"], "active");
    let bound = c.proof(1, "/shared/fenced", "/shared/fenced");
    let released = c
        .command(1, PROJECT, "work_recover", recovery, Some(&bound))
        .await
        .unwrap();
    assert_eq!(released["status_category"], "blocked");
    assert_eq!(
        c.command(
            1,
            PROJECT,
            "work_claim",
            json!({"task_id":"fenced","expected_revision":3}),
            Some(&bound)
        )
        .await
        .unwrap()["task"]["status_category"],
        "active"
    );
}

async fn check_status_remap_during_claim(c: &Case) {
    c.ticket(PROJECT, "remapped", false, false).await;
    let mut status_writer = c.fixture.pool.begin().await.unwrap();
    checklist_store_core::lock_project_work(&mut status_writer, PROJECT)
        .await
        .unwrap();
    let claim = c.claim(0, PROJECT, "remapped", None);
    tokio::pin!(claim);
    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut claim)
            .await
            .is_err()
    );
    sqlx::query(
        "UPDATE checklist.statuses SET category='parked' WHERE project_id=$1 AND id='queued'",
    )
    .bind(PROJECT)
    .execute(&mut *status_writer)
    .await
    .unwrap();
    status_writer.commit().await.unwrap();
    assert_eq!(denied(claim.await), "INVALID_TRANSITION");
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.attempts WHERE task_id='remapped'")
            .fetch_one(&c.fixture.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}

async fn check_signed_owner_claim(c: &Case) {
    use checklist_store_admission::{
        CommandOutcome, ReceiptBody, ReceiptOutcome, Terminal, TransactionWork,
    };
    sqlx::query(
        "UPDATE checklist.statuses SET category='queued' WHERE project_id=$1 AND id='queued'",
    )
    .bind(PROJECT)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    c.ticket(PROJECT, "signed", true, false).await;
    c.fixture.store.prepare_event_window().await.unwrap();
    let args = claim_args("signed");
    let signed = sign_command(&c.fixture, "work_claim", Some(PROJECT), &args).await;
    let receipt = c
        .fixture
        .service
        .submit_owner(
            &c.fixture.owner.access_token,
            signed.command("work_claim", Some(PROJECT), &args),
            |db, owner| {
                let args = args.clone();
                Box::pin(async move {
                    let prepared = prepare(db, "work_claim", PROJECT, &args, None)
                        .await
                        .map_err(store_error)?;
                    let result = authority::apply(
                        db,
                        &prepared,
                        "work_claim",
                        &args,
                        Subject::Owner(&owner),
                        None,
                    )
                    .await
                    .map_err(store_error)?;
                    let mut payload = result.outcome;
                    assert!(checklist_api::authority::take_claim_token(&mut payload).is_some());
                    let mut work = TransactionWork::new(CommandOutcome::Complete(
                        Terminal::Success(ReceiptBody::Inline(payload)),
                    ));
                    work.events = result.events;
                    Ok(work)
                })
            },
        )
        .await
        .unwrap();
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(result))) => {
            assert_eq!(result["task"]["status_category"], "active");
            assert!(result.get("claim_token").is_none());
        }
        _ => panic!("expected a signed, redacted work receipt"),
    }
}

fn store_error(error: ReadError) -> checklist_store_core::Error {
    match error {
        ReadError::Auth(error) => error.into(),
        ReadError::Rule(code, _) => panic!("unexpected signed owner refusal: {code}"),
    }
}
