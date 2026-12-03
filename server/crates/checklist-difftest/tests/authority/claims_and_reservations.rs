use super::*;
use checklist_domain::authority::VerifiedHostFiles;

pub(crate) async fn claim_and_owner() -> Value {
    let c = Case::new().await;
    c.ticket(PROJECT, "race", false, false).await;
    c.ticket(PROJECT, "owner", true, false).await;
    c.ticket(PROJECT, "planned", false, true).await;
    let (a, b) = tokio::join!(
        c.claim(0, PROJECT, "race", None),
        c.claim(1, PROJECT, "race", None)
    );
    let (winner, loser) = match (a, b) {
        (Ok(w), Err(e)) | (Err(e), Ok(w)) => (w, e),
        _ => panic!("exactly one claim must commit"),
    };
    assert!(matches!(
        denied(Err(loser)),
        "CLAIM_CONFLICT" | "REVISION_CONFLICT"
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM checklist.attempts WHERE task_id='race'"
        )
        .fetch_one(&c.fixture.pool)
        .await
        .unwrap(),
        1
    );
    json!({"one_winner":true,"status":winner["task"]["status_category"],
        "owner":denied(c.claim(0,PROJECT,"owner",None).await),
        "planned_preference":c.claim(0,PROJECT,"planned",None).await.unwrap()["task"]["status_category"]})
}

pub(crate) async fn reservation() -> Value {
    let c = Case::new().await;
    seed_reservation_tickets(&c).await;
    let writer = c.proof(0, "/shared/src", "/shared/link");
    c.claim(0, PROJECT, "writer", Some(&writer)).await.unwrap();
    let exact = c.proof(1, "/shared/src", "/shared/second-link");
    let exact_alias = denied(c.claim(1, PROJECT, "exact", Some(&exact)).await);
    let ancestor = denied(
        c.claim(1, PROJECT, "ancestor", Some(&c.proof(1, ROOT, ROOT)))
            .await,
    );
    let descendant = denied(
        c.claim(
            1,
            PROJECT,
            "descendant",
            Some(&c.proof(1, "/shared/src/nested", "/shared/src/nested")),
        )
        .await,
    );
    let (foreign, component_boundary, long_path) = observe_reservation_boundaries(&c).await;
    assert_shared_storage_serializes(&c).await;
    assert_verified_scope_required(&c).await;
    assert_collision_and_inactive_scope(&c, &exact).await;
    benchmark(&c).await;
    json!({"exact_alias":exact_alias,"ancestor":ancestor,"descendant":descendant,"cross_project":denied(foreign),
        "long_path":long_path,"component_boundary":component_boundary})
}

async fn benchmark(c: &Case) {
    // Keep live writers in the same namespace. Keep one colliding digest on a
    // disjoint active row so the successful benchmark also proves byte comparison.
    let mut db = c.fixture.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
       SELECT $1,'seed-'||n,'seed-'||n,1,'epic','queued','fixture','ready' FROM generate_series(0,511) n")
        .bind(PROJECT).execute(&mut *db).await.unwrap();
    sqlx::query("INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state)
       SELECT $1,'seed-attempt-'||n,1,'seed-'||n,'implementation','active' FROM generate_series(0,511) n")
        .bind(PROJECT).execute(&mut *db).await.unwrap();
    sqlx::query("INSERT INTO checklist.reservations(project_id,attempt_id,ordinal,scope_kind,permission,
         storage_id,canonical_path,declared_path,path_digest)
       SELECT $1,'seed-attempt-'||n,0,'file','write',$2,p,p,sha256(convert_to(p,'UTF8'))
         FROM generate_series(0,511) n CROSS JOIN LATERAL (SELECT '/shared/seed/'||n||'/nested/leaf') path(p)")
        .bind(PROJECT).bind(NAMESPACE).execute(&mut *db).await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_path_prefixes(storage_id,prefix_digest,project_id,attempt_id,ordinal)
       SELECT r.storage_id,p.prefix_digest,r.project_id,r.attempt_id,r.ordinal
         FROM checklist.reservations r CROSS JOIN LATERAL checklist.authority_path_prefixes(r.canonical_path) p(prefix_digest)
        WHERE r.project_id=$1 AND r.attempt_id LIKE 'seed-attempt-%'")
        .bind(PROJECT).execute(&mut *db).await.unwrap();
    db.commit().await.unwrap();
    let mut samples = Vec::new();
    let path = "/shared/benchmark";
    sqlx::query(
        "UPDATE checklist.reservations SET path_digest=sha256(convert_to($1,'UTF8'))
        WHERE attempt_id='seed-attempt-0'",
    )
    .bind(path)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.reservation_path_prefixes(storage_id,prefix_digest,project_id,attempt_id,ordinal)
        VALUES($1,sha256(convert_to($2,'UTF8')),$3,'seed-attempt-0',0)")
        .bind(NAMESPACE).bind(path).bind(PROJECT).execute(&c.fixture.pool).await.unwrap();
    let proof = c.proof(0, path, path);
    for n in 0..32 {
        let task = format!("sample-{n}");
        c.ticket(PROJECT, &task, false, false).await;
        let (attempt, lock) = c
            .execute(0, PROJECT, "work_claim", claim_args(&task), Some(&proof))
            .await
            .unwrap();
        let mut release = holder(&attempt);
        release["reason"] = json!("sample complete");
        c.command(0, PROJECT, "work_release", release, None)
            .await
            .unwrap();
        samples.push(lock.as_micros());
    }
    samples.sort_unstable();
    println!(
        "3C claim lock 512 same-namespace seeded active writes, 32 samples, microseconds p50={} p95={} max={}",
        samples[15], samples[30], samples[31]
    );
    assert!(samples[30] < 500_000, "500 ms interactive lock budget");
}

pub(crate) async fn children() -> Value {
    let c = Case::new().await;
    c.ticket(PROJECT, "parent", false, false).await;
    let root = c.command(0,PROJECT,"work_claim",
        json!({"task_id":"parent","expected_revision":1,"lane_scopes":[{"lane_id":"worker","units":3}]}),
        Some(&c.proof(0,"/shared/tree","/shared/tree"))).await.unwrap();
    let (b, overlap, sibling_full) = check_child_scope_limits(&c, &root).await;
    let parent_release = check_parent_release_and_adjustment(&c, &root).await;
    let (replacement, ended) = hand_off_and_release_child(&c, &b).await;
    json!({"same_parent":b["parent_attempt_id"]==root["id"],"parent_kept":b["task"]["active_attempt_id"]==root["id"],
       "overlap":overlap,"sibling_full":sibling_full,"parent_release":parent_release,"child_release":ended["state"],
       "handoff_source":c.history(&b).await["state"],"handoff_units":replacement["lane_scopes"][0]["units"],
       "handoff_parent_kept":replacement["parent_attempt_id"]==root["id"] && replacement["task"]["active_attempt_id"]==root["id"]})
}

async fn seed_reservation_tickets(c: &Case) {
    for task in [
        "writer",
        "exact",
        "ancestor",
        "descendant",
        "lookalike",
        "long",
        "race-one",
        "quiet",
    ] {
        c.ticket(PROJECT, task, false, false).await;
    }
    for task in ["foreign", "race-two"] {
        c.ticket(OTHER_PROJECT, task, false, false).await;
    }
}

async fn assert_shared_storage_serializes(c: &Case) {
    let a = c.proof(0, "/shared/concurrent", "/shared/concurrent");
    let b = c.proof(4, "/shared/concurrent/child", "/shared/concurrent/child");
    let (x, y) = tokio::join!(
        c.claim(0, PROJECT, "race-one", Some(&a)),
        c.claim(4, OTHER_PROJECT, "race-two", Some(&b))
    );
    match (x, y) {
        (Ok(_), Err(ReadError::Rule("SCOPE_CONFLICT", details)))
        | (Err(ReadError::Rule("SCOPE_CONFLICT", details)), Ok(_)) => {
            assert_eq!(details, json!({}))
        }
        _ => panic!("the same physical storage fence must serialize projects"),
    }
}

async fn assert_verified_scope_required(c: &Case) {
    assert!(
        VerifiedFiles::from_verified_host(VerifiedHostFiles {
            workspace: "w".into(),
            workspace_revision: 1,
            root_fingerprint: [0; 32],
            session: "s".into(),
            generation: 1,
            storage: NAMESPACE,
            root: ROOT,
            files: vec![FileScope {
                storage_id: NAMESPACE.into(),
                canonical_path: "/sharedness/x".into(),
                declared_path: "/shared/link".into(),
                access: Access::Write
            }]
        })
        .is_err()
    );
    let unproven = c
        .command(
            1,
            PROJECT,
            "work_claim",
            json!({"task_id":"quiet","expected_revision":1,
        "file_scopes":[{"path":"unproven","access":"write"}]}),
            None,
        )
        .await;
    assert_eq!(denied(unproven), "FILE_ACCESS_REQUIRED");
}

async fn assert_collision_and_inactive_scope(c: &Case, exact: &VerifiedFiles) {
    // Simulate a collision and a retained inactive row. Neither is a conflict.
    sqlx::query("UPDATE checklist.reservations SET path_digest=(SELECT path_digest FROM checklist.reservations WHERE canonical_path='/shared/src')
       WHERE canonical_path='/shared/src-other'").execute(&c.fixture.pool).await.unwrap();
    assert_eq!(
        denied(c.claim(1, PROJECT, "exact", Some(exact)).await),
        "SCOPE_CONFLICT"
    );
    let inactive: String = sqlx::query_scalar("SELECT active_attempt_id::text FROM checklist.tickets WHERE project_id=$1 AND id='lookalike'")
       .bind(PROJECT).fetch_one(&c.fixture.pool).await.unwrap();
    sqlx::query("UPDATE checklist.attempts SET state='released' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(inactive)
        .execute(&c.fixture.pool)
        .await
        .unwrap();
    assert!(
        c.claim(
            1,
            PROJECT,
            "quiet",
            Some(&c.proof(1, "/shared/src-other", "/shared/src-other"))
        )
        .await
        .is_ok()
    );
}

async fn observe_reservation_boundaries(c: &Case) -> (Result<Value, ReadError>, bool, bool) {
    let foreign = c
        .claim(
            4,
            OTHER_PROJECT,
            "foreign",
            Some(&c.proof(4, "/shared/src", "/shared/other-root-alias")),
        )
        .await;
    assert!(
        matches!(&foreign, Err(ReadError::Rule("SCOPE_CONFLICT", details)) if *details==json!({}))
    );
    let component_boundary = c
        .claim(
            1,
            PROJECT,
            "lookalike",
            Some(&c.proof(1, "/shared/src-other", "/shared/src-other")),
        )
        .await
        .is_ok();
    let long = format!("/shared/{}file", "nested/".repeat(83));
    let long_path = c
        .claim(1, PROJECT, "long", Some(&c.proof(1, &long, &long)))
        .await
        .unwrap()["file_scopes"][0]["path"]
        == long;
    (foreign, component_boundary, long_path)
}

async fn check_child_scope_limits(c: &Case, root: &Value) -> (Value, &'static str, &'static str) {
    let a = c
        .command(
            0,
            PROJECT,
            "work_delegate",
            child_offer(c, root, 1, 2),
            Some(&c.proof(0, "/shared/tree/a", "/shared/tree/a")),
        )
        .await
        .unwrap();
    let b = accept_child(c, 1, &a).await.unwrap();
    let no = c
        .command(
            0,
            PROJECT,
            "work_delegate",
            child_offer(c, root, 2, 1),
            Some(&c.proof(0, "/shared/tree/a/deep", "/shared/tree/a/deep")),
        )
        .await
        .unwrap();
    let overlap = denied(accept_child(c, 2, &no).await);
    let no = c
        .command(
            0,
            PROJECT,
            "work_delegate",
            child_offer(c, root, 2, 2),
            Some(&c.proof(0, "/shared/tree/b", "/shared/tree/b")),
        )
        .await
        .unwrap();
    let sibling_full = denied(accept_child(c, 2, &no).await);
    (b, overlap, sibling_full)
}

async fn check_parent_release_and_adjustment(c: &Case, root: &Value) -> &'static str {
    let mut release = holder(root);
    release["reason"] = json!("parents wait for children");
    let parent_release = denied(c.command(0, PROJECT, "work_release", release, None).await);
    let mut adjust = holder(root);
    adjust["lane_scopes"] = json!([{"lane_id":"worker","units":1}]);
    assert_eq!(
        denied(
            c.command(0, PROJECT, "work_scope_adjust", adjust, None)
                .await
        ),
        "CHILD_WRITERS_ACTIVE"
    );
    let sibling_offer = c
        .command(
            0,
            PROJECT,
            "work_delegate",
            child_offer(c, root, 2, 1),
            None,
        )
        .await
        .unwrap();
    accept_child(c, 2, &sibling_offer).await.unwrap();
    parent_release
}

async fn hand_off_and_release_child(c: &Case, b: &Value) -> (Value, Value) {
    let mut handoff = holder(b);
    handoff["target_session_id"] = json!(c.session(3));
    handoff["summary"] = json!("Continue the delegated work");
    let offered = c
        .command(1, PROJECT, "work_handoff_offer", handoff, None)
        .await
        .unwrap();
    let replacement = c
        .command(
            3,
            PROJECT,
            "work_handoff_accept",
            json!({"offer_id":id(&offered)}),
            None,
        )
        .await
        .unwrap();
    let mut release = holder(&replacement);
    release["reason"] = json!("finished child");
    let ended = c
        .command(3, PROJECT, "work_release", release, None)
        .await
        .unwrap();
    (replacement, ended)
}

fn child_offer(c: &Case, root: &Value, child: usize, lane: i32) -> Value {
    let mut input = holder(root);
    input["child_session_id"] = json!(c.session(child));
    input["lane_scopes"] = json!([{"lane_id":"worker","units":lane}]);
    input
}

async fn accept_child(c: &Case, agent: usize, offer: &Value) -> Result<Value, ReadError> {
    c.command(
        agent,
        PROJECT,
        "work_child_accept",
        json!({"delegation_id":id(offer)}),
        None,
    )
    .await
}
