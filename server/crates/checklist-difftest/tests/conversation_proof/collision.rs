use super::*;
use checklist_store_runtime::activity::{CursorKey, HistoryQuery, HistorySubject};
use checklist_store_runtime::desktop_observations::{
    DesktopProvider, Observation, ProcessProof, RegistryProof, Target,
};
use checklist_store_runtime::identity::ActivityAuthority;
use fixtures::PROJECT;

async fn collision_fixture() -> Fixture {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    f
}

#[checklist_test_pg::pg_test]
async fn conversation_proof_l2_reported_uuid_collision_flags_both_generations() {
    let f = collision_fixture().await;
    let (key, machine, binding) = desktop_machine(&f).await;
    let mut other_binding = binding.clone();
    other_binding.conversation = worker_generation(2).to_string();
    let access = &machine.access_token;
    let other = f.agent(&key, &machine, &other_binding).await;
    let mut target = target(worker_generation(1));
    let reported = Uuid::new_v4();
    target.reported_uuid = Some(reported);
    let envelope = issue(&f, &machine, &binding, &target).await;
    let incumbent = f
        .service
        .enroll_agent_with_proof(
            access,
            signed_enrollment(&key, &binding, &envelope),
            Some(&target),
        )
        .await
        .unwrap();

    let mut second = target.clone();
    second.worker_generation = worker_generation(2);
    second.delivery_attempt = Uuid::new_v4();
    let attempted = issue(&f, &machine, &other_binding, &second).await;
    error_code(
        f.service
            .enroll_agent_with_proof(
                access,
                signed_enrollment(&key, &other_binding, &attempted),
                Some(&second),
            )
            .await,
        "FORBIDDEN",
    );
    let owner = roster_item(&f, &incumbent.issuer_id).await;
    assert_eq!(
        owner["proven_location"]["worker_generation"],
        binding.conversation
    );
    assert_eq!(
        owner["reported_location"]["conversation_uuid"],
        json!(reported)
    );
    assert_eq!(
        owner["reported_uuid_collision"][0]["refused_worker_generation"],
        other_binding.conversation
    );
    let refused = roster_item(&f, &other.issuer_id).await;
    assert_eq!(
        refused["reported_uuid_collision"][0]["incumbent_session"],
        incumbent.issuer_id
    );
    assert!(refused["reported_location"].is_null());
    assert!(refused["proven_location"].is_null());

    check_same_generation(&f, &key, &machine, &binding, &target, &incumbent.issuer_id).await;
}

async fn check_same_generation(
    f: &Fixture,
    key: &Key,
    machine: &Credentials,
    binding: &BrokerBinding,
    target: &ConversationProofTarget,
    initial_session: &str,
) {
    let access = &machine.access_token;
    let (mut changed, mut retry) = (target.clone(), target.clone());
    changed.reported_uuid = Some(Uuid::new_v4());
    let replacement = issue(f, machine, binding, &changed).await;
    error_code(
        f.service
            .enroll_agent_with_proof(
                access,
                signed_enrollment(key, binding, &replacement),
                Some(&changed),
            )
            .await,
        "FORBIDDEN",
    );
    retry.delivery_attempt = Uuid::new_v4();
    let again = issue(f, machine, binding, &retry).await;
    let again = f
        .service
        .enroll_agent_with_proof(
            access,
            signed_enrollment(key, binding, &again),
            Some(&retry),
        )
        .await
        .unwrap();
    assert_eq!(again.issuer_id, initial_session);
}

#[checklist_test_pg::pg_test]
async fn conversation_proof_l2_reported_uuid_parallel_collision_and_retired_reuse() {
    let f = collision_fixture().await;
    let (key, machine, first) = desktop_machine(&f).await;
    let reported = Uuid::new_v4();
    let worker = |id| {
        let mut binding = first.clone();
        let mut candidate = target(worker_generation(id));
        binding.conversation = candidate.worker_generation.to_string();
        candidate.reported_uuid = Some(reported);
        (binding, candidate)
    };
    let a = worker(1);
    let b = worker(2);
    let (one, two) = tokio::join!(
        deliver(&f, (&key, &machine), &a),
        deliver(&f, (&key, &machine), &b),
    );
    let (winner, winner_binding, refused) = match (one, two) {
        (Ok(winner), Err(error)) => (winner, a.0, (b, error)),
        (Err(error), Ok(winner)) => (winner, b.0, (a, error)),
        _ => panic!("expected a single reported UUID holder"),
    };
    let (mut refused, error) = refused;
    error_code::<()>(Err(error), "FORBIDDEN");

    let third = worker(3);
    error_code(deliver(&f, (&key, &machine), &third).await, "FORBIDDEN");
    let history = roster_item(&f, &winner.issuer_id).await;
    let flags = history["reported_uuid_collision"].as_array().unwrap();
    assert_eq!(flags.len(), 2);
    assert_eq!(
        flags[0]["refused_worker_generation"],
        refused.0.conversation
    );
    assert_eq!(flags[1]["refused_worker_generation"], third.0.conversation);
    let durable = collision_history(&f, &f.owner).await;
    assert_eq!(durable.len(), 2);
    assert_eq!(
        durable[0]["refused_worker_generation"],
        refused.0.conversation
    );
    assert_eq!(
        durable[1]["refused_worker_generation"],
        third.0.conversation
    );

    retire_verified(&f, &machine, &winner, &winner_binding).await;
    refused.1.delivery_attempt = Uuid::new_v4();
    let next = deliver(&f, (&key, &machine), &refused).await.unwrap();
    assert_ne!(next.issuer_id, winner.issuer_id);
    assert_eq!(
        roster_item(&f, &next.issuer_id).await["reported_location"]["conversation_uuid"],
        json!(reported)
    );
}

#[checklist_test_pg::pg_test]
async fn conversation_proof_l2_collision_history_survives_a_full_roster_field() {
    let f = collision_fixture().await;
    let (key, machine, binding) = desktop_machine(&f).await;
    let mut first = target(worker_generation(1));
    first.reported_uuid = Some(Uuid::new_v4());
    let incumbent = deliver(&f, (&key, &machine), &(binding.clone(), first.clone()))
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.sessions SET reported_uuid_collision=
                 jsonb_build_array(jsonb_build_object('fixture_padding',repeat('x',16340))) WHERE id=$1")
        .bind(&incumbent.issuer_id).execute(&f.pool).await.unwrap();

    let mut contender = binding;
    contender.conversation = worker_generation(2).to_string();
    let mut second = target(worker_generation(2));
    second.reported_uuid = first.reported_uuid;
    let attempt = issue(&f, &machine, &contender, &second).await;
    for _ in 0..2 {
        error_code(
            f.service
                .enroll_agent_with_proof(
                    &machine.access_token,
                    signed_enrollment(&key, &contender, &attempt),
                    Some(&second),
                )
                .await,
            "FORBIDDEN",
        );
    }
    let durable = collision_history(&f, &f.owner).await;
    assert_eq!(durable.len(), 1);
    assert_eq!(
        durable[0]["refused_worker_generation"],
        contender.conversation
    );
    assert_eq!(durable[0]["reported_uuid"], json!(second.reported_uuid));
    assert_eq!(
        durable[0]["delivery_attempt"],
        json!(second.delivery_attempt)
    );
    assert_eq!(durable[0]["incumbent_session"], incumbent.issuer_id);
    assert!(collision_history(&f, &incumbent).await.is_empty());
    let roster = roster_item(&f, &incumbent.issuer_id).await;
    assert_eq!(
        roster["reported_uuid_collision"][0]["fixture_padding"]
            .as_str()
            .unwrap()
            .len(),
        16340
    );
}

async fn collision_history(f: &Fixture, caller: &Credentials) -> Vec<Value> {
    let auth = ActivityAuthority::new(f.service.clone(), &caller.access_token).unwrap();
    let mut output = Vec::new();
    f.store
        .activity_history(
            &auth,
            &CursorKey::new(1, [29; 32]),
            HistoryQuery {
                project: PROJECT,
                subject: HistorySubject::Project,
                after: None,
                limit: None,
            },
            &mut output,
        )
        .await
        .unwrap();
    let page: Value = serde_json::from_slice(&output).unwrap();
    page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["kind"] == "conversation_proof_uuid_collision")
        .map(|event| event["data"].clone())
        .collect()
}

async fn deliver(
    f: &Fixture,
    (key, machine): (&Key, &Credentials),
    (binding, candidate): &(BrokerBinding, ConversationProofTarget),
) -> Result<Credentials, checklist_store_core::AuthError> {
    let envelope = issue(f, machine, binding, candidate).await;
    f.service
        .enroll_agent_with_proof(
            &machine.access_token,
            signed_enrollment(key, binding, &envelope),
            Some(candidate),
        )
        .await
}

async fn retire_verified(
    f: &Fixture,
    machine: &Credentials,
    winner: &Credentials,
    binding: &BrokerBinding,
) {
    let target = Target {
        project_id: PROJECT.into(),
        session_id: winner.issuer_id.clone(),
        recipient_generation: winner.issuer_generation.parse().unwrap(),
        installation: binding.native_installation.clone(),
        conversation: binding.conversation.parse().unwrap(),
        provider: DesktopProvider::Claude,
    };
    let process = || ProcessProof::Gone {
        digest: Digest::hash(b"recorded process witness"),
    };
    let incomplete = f
        .service
        .desktop_observation(
            &machine.access_token,
            &target,
            Observation::Closure {
                process: process(),
                registry: RegistryProof::Unavailable,
            },
        )
        .await
        .unwrap();
    assert_eq!(incomplete["state"], "unknown");
    let closed = f
        .service
        .desktop_observation(
            &machine.access_token,
            &target,
            Observation::Closure {
                process: process(),
                registry: RegistryProof::Absent {
                    digest: Digest::hash(b"recorded registry witness"),
                },
            },
        )
        .await
        .unwrap();
    assert_eq!(closed["state"], "ended");
}

pub(super) async fn roster_item(f: &Fixture, session: &str) -> Value {
    sqlx::query_scalar(
        "SELECT item FROM checklist.agents_roster_sessions WHERE project_id=$1 AND session_id=$2",
    )
    .bind(PROJECT)
    .bind(session)
    .fetch_one(&f.pool)
    .await
    .unwrap()
}

#[checklist_test_pg::pg_test]
async fn conversation_proof_l2_app_level_downgrade_cannot_flag_another_worker() {
    let f = collision_fixture().await;
    let (key, machine, binding) = desktop_machine(&f).await;
    let mut sibling = binding.clone();
    sibling.conversation = worker_generation(2).to_string();
    let first = app_target();
    let mut second = target(worker_generation(2));
    second.reported_uuid = Some(Uuid::new_v4());
    let mut sessions = Vec::new();
    for (binding, proof) in [(&binding, &first), (&sibling, &second)] {
        let envelope = issue(&f, &machine, binding, proof).await;
        let result = f
            .service
            .enroll_agent_with_proof(
                &machine.access_token,
                signed_enrollment(&key, binding, &envelope),
                Some(proof),
            )
            .await
            .unwrap();
        sessions.push(result.issuer_id);
    }

    let mut downgrade = target(first.worker_generation);
    downgrade.reported_uuid = second.reported_uuid;
    let envelope = issue(&f, &machine, &binding, &downgrade).await;
    error_code(
        f.service
            .enroll_agent_with_proof(
                &machine.access_token,
                signed_enrollment(&key, &binding, &envelope),
                Some(&downgrade),
            )
            .await,
        "FORBIDDEN",
    );
    for session in sessions {
        assert!(roster_item(&f, &session).await["reported_uuid_collision"].is_null());
    }
}

#[checklist_test_pg::pg_test]
async fn conversation_proof_l2_contenders_with_prior_reports_flag_reciprocal_collisions() {
    let f = collision_fixture().await;
    let (key, machine, first) = desktop_machine(&f).await;
    let mut second = first.clone();
    second.conversation = worker_generation(2).to_string();
    let mut first_target = target(worker_generation(1));
    first_target.reported_uuid = Some(Uuid::new_v4());
    let mut second_target = target(worker_generation(2));
    second_target.reported_uuid = Some(Uuid::new_v4());
    let access = &machine.access_token;
    let enroll = |binding: &BrokerBinding, envelope: &Envelope, candidate| {
        f.service.enroll_agent_with_proof(
            access,
            signed_enrollment(&key, binding, envelope),
            Some(candidate),
        )
    };
    let one = issue(&f, &machine, &first, &first_target).await;
    let two = issue(&f, &machine, &second, &second_target).await;
    let a = enroll(&first, &one, &first_target).await.unwrap();
    let b = enroll(&second, &two, &second_target).await.unwrap();

    let mut claim_a = target(worker_generation(1));
    claim_a.reported_uuid = second_target.reported_uuid;
    let mut claim_b = target(worker_generation(2));
    claim_b.reported_uuid = first_target.reported_uuid;
    let cross_a = issue(&f, &machine, &first, &claim_a).await;
    let cross_b = issue(&f, &machine, &second, &claim_b).await;
    let (left, right) = tokio::join!(
        enroll(&first, &cross_a, &claim_a),
        enroll(&second, &cross_b, &claim_b)
    );
    error_code(left, "FORBIDDEN");
    error_code(right, "FORBIDDEN");
    let used: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.auth_challenges WHERE id IN ($1,$2) AND used_at IS NOT NULL",
    ).bind(cross_a.challenge_id).bind(cross_b.challenge_id).fetch_one(&f.pool).await.unwrap();
    assert_eq!(used, 2);
    for (session, candidate) in [(a, first_target), (b, second_target)] {
        let item = roster_item(&f, &session.issuer_id).await;
        assert_eq!(
            item["reported_location"]["conversation_uuid"],
            json!(candidate.reported_uuid)
        );
        assert!(!item["reported_uuid_collision"].is_null());
    }
}
