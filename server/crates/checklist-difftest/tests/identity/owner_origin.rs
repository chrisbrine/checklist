#[checklist_test_pg::pg_test]
async fn agent_machine_and_replay_cannot_create_owner_origin() {
    let f = Fixture::new().await;
    let (host_key, machine) = f.machine(Permission::Write).await;
    let agent = f.agent(&host_key, &machine, &native_binding()).await;
    let baseline = f.count_owner_proofs().await;
    let payload = json!({"request_id":"request","form_revision":"1","answer":"fixture"});
    assert_stale_owner_grant_refused(&f, &payload).await;
    let signed = sign_command(&f, ANSWER, Some(PROJECT), &payload).await;
    assert_owner_admission_restrictions(
        &f,
        &payload,
        &signed,
        [&agent.access_token, &machine.access_token],
    )
    .await;
    assert_eq!(f.count_owner_proofs().await, baseline);
    assert_eq!(f.count_responses().await, 0);
    let original = assert_owner_receipt_replay(&f, &payload, &signed).await;
    assert_fresh_owner_receipt_replay(&f, &payload, &signed, &original).await;
    assert_eq!(f.count_owner_proofs().await, baseline + 1);
    assert_eq!(f.count_responses().await, 1);
}

async fn assert_stale_owner_grant_refused(f: &Fixture, payload: &Value) {
    let stale_grant = sign_command(f, ANSWER, Some(PROJECT), payload).await;
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2",
    ).bind(PROJECT).bind(OWNER_ID).execute(&f.pool).await.expect("advance synthetic project grant");
    error_code(
        f.service
            .submit_owner(
                &f.owner.access_token,
                stale_grant.command(ANSWER, Some(PROJECT), payload),
                write_owner_response,
            )
            .await,
        "OWNER_PROOF_REFUSED",
    );
}

async fn assert_owner_admission_restrictions(
    f: &Fixture,
    payload: &Value,
    signed: &Signed,
    tokens: [&str; 2],
) {
    for token in tokens {
        error_code(
            f.service
                .submit_owner(
                    token,
                    signed.command(ANSWER, Some(PROJECT), payload),
                    write_owner_response,
                )
                .await,
            "FORBIDDEN",
        );
    }
    let mut missing_admission = signed.command(ANSWER, Some(PROJECT), payload);
    missing_admission.admission = None;
    error_code(
        f.service
            .submit_owner(
                &f.owner.access_token,
                missing_admission,
                write_owner_response,
            )
            .await,
        "COMMAND_ADMISSION_REQUIRED",
    );
    let forged = json!({"request_id":"request","origin":"human_ui"});
    error_code(
        f.service
            .submit_owner(
                &f.owner.access_token,
                signed.command(ANSWER, Some(PROJECT), &forged),
                write_owner_response,
            )
            .await,
        "INVALID_INPUT",
    );
    let changed = json!({"request_id":"request","form_revision":"2","answer":"fixture"});
    error_code(
        f.service
            .submit_owner(
                &f.owner.access_token,
                signed.command(ANSWER, Some(PROJECT), &changed),
                write_owner_response,
            )
            .await,
        "OWNER_PROOF_REFUSED",
    );
    error_code(
        f.service
            .submit_owner(
                &f.owner.access_token,
                signed.command(ANSWER, Some(OTHER_PROJECT), payload),
                write_owner_response,
            )
            .await,
        "OWNER_PROOF_REFUSED",
    );
}

async fn assert_owner_receipt_replay(f: &Fixture, payload: &Value, signed: &Signed) -> Receipt {
    let original = f
        .service
        .submit_owner(
            &f.owner.access_token,
            signed.command(ANSWER, Some(PROJECT), payload),
            write_owner_response,
        )
        .await
        .expect("one signed owner admission");
    let replay = f
        .service
        .submit_owner(
            &f.owner.access_token,
            signed.command(ANSWER, Some(PROJECT), payload),
            |_, _| Box::pin(async { panic!("a replay cannot execute") }),
        )
        .await
        .expect("same retained result");
    assert_eq!(original, replay);
    let read = f
        .service
        .owner_receipt(&f.owner.access_token, Some(PROJECT), &original.command_id)
        .await
        .expect("recover retained reply");
    assert_eq!(original, read);
    original
}

async fn assert_fresh_owner_receipt_replay(
    f: &Fixture,
    payload: &Value,
    signed: &Signed,
    original: &Receipt,
) {
    let fresh = f
        .service
        .owner_challenge(
            &f.owner.access_token,
            ANSWER,
            Some(PROJECT),
            original.command_id.parse().expect("original command ID"),
            command_digest(ANSWER, Some(PROJECT), payload),
        )
        .await
        .expect("new challenge for exact retained command");
    let headers = checklist_store_identity::owner::OwnerHeaders {
        device_id: f.owner.issuer_id.clone(),
        challenge_id: fresh.envelope.challenge_id,
        signature: f.owner_key.sign(&fresh.envelope),
    };
    let mut same_intent = signed.command(ANSWER, Some(PROJECT), payload);
    same_intent.signature = Some(&headers);
    same_intent.admission = None;
    let fresh_replay = f
        .service
        .submit_owner(&f.owner.access_token, same_intent, |_, _| {
            Box::pin(async { panic!("a fresh signature cannot run an exact terminal replay") })
        })
        .await
        .expect("fresh signature can recover the same receipt");
    assert_eq!(original, &fresh_replay);
    let new_id = f
        .service
        .mint(&f.owner.access_token, Audience::Owner)
        .await
        .expect("new ID");
    let new_id_text = new_id.command_id.to_string();
    let mut replay = signed.command(ANSWER, Some(PROJECT), payload);
    replay.command_id = &new_id_text;
    replay.admission = Some(new_id.proof());
    error_code(
        f.service
            .submit_owner(&f.owner.access_token, replay, write_owner_response)
            .await,
        "OWNER_PROOF_REFUSED",
    );
}

fn write_owner_response(db: &mut PgConnection, proof: VerifiedOwner) -> CommandFuture<'_> {
    Box::pin(async move {
        sqlx::query(
            "INSERT INTO checklist.request_responses
            (project_id,id,request_id,revision,form_revision,origin,proof_id,created_at,payload)
         VALUES ($1,$2,'request',1,1,'owner_verified',$3,clock_timestamp(),'{}')",
        )
        .bind(PROJECT)
        .bind(Uuid::new_v4().to_string())
        .bind(proof.proof_id())
        .execute(db)
        .await?;
        Ok(terminal())
    })
}
