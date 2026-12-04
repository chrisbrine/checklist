use super::*;

pub(super) async fn check_rule_switch() {
    let f = fixture().await;
    let (broker_key, machine) = f.machine(Permission::Write).await;
    let worker = f.agent(&broker_key, &machine, &native_binding()).await;
    let worker = &worker.access_token;
    let owner = &f.owner.access_token;
    let routes = Routes::new(&f).await;
    let trace: Value =
        serde_json::from_str(SWIFT_EXPECTATIONS).expect("source-derived fixture fragment");
    let steps = trace["steps"].as_array().expect("ordered steps");
    let disable = &steps[1]["parameters"];

    let initial_tag = check_initial_read(&routes, worker, &steps[0]["expect"]).await;
    let intended = routes.mint(owner).await;
    let envelope = routes.challenge(owner, &intended, disable).await;
    let mutation = (&intended, &envelope, disable);
    check_refused_saves(&f, &routes, worker, &broker_key, mutation).await;
    expect_settings(
        &response(routes.read(PROJECT).bearer_auth(worker), 200)
            .await
            .1,
        &steps[0]["expect"],
    );

    let saved = check_disable_save(&f, &routes, worker, steps, &initial_tag, mutation).await;
    check_replays_and_revision_fence(&f, &routes, mutation, &saved).await;
    let restore_envelope = check_restore(&f, &routes, worker, steps).await;
    check_policy_history(
        &f,
        &trace,
        steps,
        envelope.challenge_id,
        restore_envelope.challenge_id,
    )
    .await;
}

async fn check_initial_read(
    routes: &Routes,
    worker: &str,
    expected: &Value,
) -> reqwest::header::HeaderValue {
    let (headers, initial) = response(routes.read(PROJECT).bearer_auth(worker), 200).await;
    expect_settings(&initial, expected);
    let initial_tag = &headers["etag"];
    assert!(
        initial_tag
            .to_str()
            .expect("ASCII ETag")
            .starts_with("\"7-")
    );
    assert_eq!(headers["cache-control"], "private, no-cache");
    response(
        routes
            .read(PROJECT)
            .bearer_auth(worker)
            .header("If-None-Match", initial_tag),
        304,
    )
    .await;
    response(
        routes
            .read(OTHER_PROJECT)
            .bearer_auth(worker)
            .header("If-None-Match", initial_tag),
        403,
    )
    .await;
    response(
        routes.read(PROJECT).header("If-None-Match", initial_tag),
        401,
    )
    .await;

    initial_tag.clone()
}

async fn check_refused_saves(
    f: &Fixture,
    routes: &Routes,
    worker: &str,
    broker_key: &Key,
    (intended, envelope, disable): (&Intent, &Envelope, &Value),
) {
    let owner = &f.owner.access_token;
    let worker_intent = routes.mint(worker).await;
    for (request, code) in [
        (
            routes.save(owner, intended, disable),
            // docs/server/api.md: fresh invalid owner proof refuses before admission.
            "OWNER_PROOF_REFUSED",
        ),
        (
            routes.save(worker, &worker_intent, disable),
            "HUMAN_CHANNEL_REQUIRED",
        ),
        (
            sign(
                routes.save(worker, intended, disable),
                envelope,
                &f.owner_key,
            ),
            "HUMAN_CHANNEL_REQUIRED",
        ),
        (
            sign(routes.save(owner, intended, disable), envelope, broker_key),
            "OWNER_PROOF_REFUSED",
        ),
        (
            sign(
                routes.save(
                    owner,
                    intended,
                    &json!({
                        "expected_revision":7,"policy":{"agent_rule_changes":"allowed"}
                    }),
                ),
                envelope,
                &f.owner_key,
            ),
            "OWNER_PROOF_REFUSED",
        ),
    ] {
        let (_, denied) = response(request, 403).await;
        assert_eq!(denied["error"]["code"], code);
        if code == "OWNER_PROOF_REFUSED" {
            assert!(denied.get("command_id").is_none());
        }
    }
    check_no_receipts(f, [intended.id, worker_intent.id]).await;
    check_invalid_save_shape(f, routes, intended, disable).await;
}

async fn check_no_receipts(f: &Fixture, ids: [Uuid; 2]) {
    let commands: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.commands WHERE command_id=ANY($1)")
            .bind(ids.map(|id| id.to_string()))
            .fetch_one(&f.pool)
            .await
            .expect("refused saves have no command receipts");
    assert_eq!(commands, 0);
}

async fn check_invalid_save_shape(
    f: &Fixture,
    routes: &Routes,
    intended: &Intent,
    disable: &Value,
) {
    let owner = &f.owner.access_token;
    let (_, missing) = response(
        routes.save(owner, intended, &json!({"policy":disable["policy"]})),
        428,
    )
    .await;
    assert_eq!(missing["error"]["code"], "REVISION_REQUIRED");
    response(routes.save(owner, intended, disable).body(format!(
        r#"{{"project_id":"{PROJECT}","expected_revision":7,"policy":{{"agent_rule_changes":"allowed","agent_rule_changes":"owner_only"}}}}"#,
    )), 400).await;
    assert_eq!(
        f.count_owner_proofs().await,
        1,
        "only the signed machine enrollment"
    );
}

async fn check_disable_save(
    f: &Fixture,
    routes: &Routes,
    worker: &str,
    steps: &[Value],
    initial_tag: &reqwest::header::HeaderValue,
    (intended, envelope, disable): (&Intent, &Envelope, &Value),
) -> Value {
    let owner = &f.owner.access_token;
    let (headers, saved) = response(
        sign(
            routes.save(owner, intended, disable),
            envelope,
            &f.owner_key,
        ),
        200,
    )
    .await;
    expect_settings(&saved, &steps[1]["expect"]);
    assert_eq!(saved["command_outcome"], "succeeded");
    assert_eq!(saved["command_id"], json!(intended.id));
    assert_eq!(headers["cache-control"], "no-store");
    let (_, read) = response(
        routes
            .read(PROJECT)
            .bearer_auth(worker)
            .header("If-None-Match", initial_tag),
        200,
    )
    .await;
    expect_settings(&read, &steps[2]["expect"]);

    saved
}

async fn check_replays_and_revision_fence(
    f: &Fixture,
    routes: &Routes,
    (intended, envelope, disable): (&Intent, &Envelope, &Value),
    saved: &Value,
) {
    let owner = &f.owner.access_token;
    let (_, replay) = response(
        sign(
            routes.save(owner, intended, disable),
            envelope,
            &f.owner_key,
        ),
        200,
    )
    .await;
    assert_eq!(replay, *saved, "exact replay returns the first receipt");
    let fresh_id = routes.mint(owner).await;
    response(
        sign(
            routes.save(owner, &fresh_id, disable),
            envelope,
            &f.owner_key,
        ),
        403,
    )
    .await;
    let stale = routes.mint(owner).await;
    let stale_envelope = routes.challenge(owner, &stale, disable).await;
    let (_, conflict) = response(
        sign(
            routes.save(owner, &stale, disable),
            &stale_envelope,
            &f.owner_key,
        ),
        412,
    )
    .await;
    assert_eq!(conflict["error"]["code"], "REVISION_CONFLICT");
    assert_eq!(conflict["error"]["details"], json!({"current_revision":8}));
    assert_eq!(conflict["command_outcome"], "rejected");
}

async fn check_restore(f: &Fixture, routes: &Routes, worker: &str, steps: &[Value]) -> Envelope {
    let owner = &f.owner.access_token;
    let restore = &steps[3]["parameters"];
    let restore_id = routes.mint(owner).await;
    let restore_envelope = routes.challenge(owner, &restore_id, restore).await;
    let (_, restored) = response(
        sign(
            routes.save(owner, &restore_id, restore),
            &restore_envelope,
            &f.owner_key,
        ),
        200,
    )
    .await;
    expect_settings(&restored, &steps[3]["expect"]);
    expect_settings(
        &response(routes.read(PROJECT).bearer_auth(worker), 200)
            .await
            .1,
        &steps[4]["expect"],
    );

    restore_envelope
}

async fn check_policy_history(
    f: &Fixture,
    trace: &Value,
    steps: &[Value],
    disabled_proof: Uuid,
    restored_proof: Uuid,
) {
    let disable = &steps[1]["parameters"];
    let restore = &steps[3]["parameters"];
    let history: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('version', version, 'policy', details->'policy')
         FROM checklist.project_revisions WHERE project_id=$1 AND family='policy_revision'
         ORDER BY version",
    )
    .bind(PROJECT)
    .fetch_all(&f.pool)
    .await
    .expect("immutable policy revisions");
    let current = &trace["policy_history"][0];
    let mut disabled_policy = current["policy"].clone();
    disabled_policy["agent_rule_changes"] = disable["policy"]["agent_rule_changes"].clone();
    let mut restored_policy = current["policy"].clone();
    restored_policy["agent_rule_changes"] = restore["policy"]["agent_rule_changes"].clone();
    assert_eq!(
        json!(history),
        json!([
            current,
            {"version":steps[1]["expect"]["policy_revision"],"policy":disabled_policy},
            {"version":steps[3]["expect"]["policy_revision"],"policy":restored_policy}
        ])
    );
    check_verified_events(f, disabled_proof, restored_proof).await;
}

async fn check_verified_events(f: &Fixture, disabled_proof: Uuid, restored_proof: Uuid) {
    let events = sqlx::query_as::<_, (String, i64, Uuid, String)>(
        "SELECT kind, entity_revision::bigint, owner_proof_id, payload->>'origin'
         FROM checklist.events WHERE project_id=$1 ORDER BY seq",
    )
    .bind(PROJECT)
    .fetch_all(&f.pool)
    .await
    .expect("verified owner event provenance");
    assert_eq!(
        events,
        [
            (
                "policy_updated".into(),
                8,
                disabled_proof,
                "human_ui".into()
            ),
            (
                "project_settings_saved".into(),
                8,
                disabled_proof,
                "human_ui".into()
            ),
            (
                "policy_updated".into(),
                9,
                restored_proof,
                "human_ui".into()
            ),
            (
                "project_settings_saved".into(),
                9,
                restored_proof,
                "human_ui".into()
            )
        ]
    );
}
