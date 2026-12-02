use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding, pair, sign_command,
};
use checklist_domain::{
    authority::{Access, FileScope, VerifiedFiles},
    identity::{Audience, BrokerBinding, EnrollmentPurpose, KeyPurpose, Permission},
};
use checklist_store::{
    authority::{self, ClosureBasis, FrozenClaim, NativeClosure, Subject},
    identity::Credentials,
    projects::ReadError,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const NAMESPACE: &str = "physical-storage";
const ROOT: &str = "/shared";

struct Case {
    fixture: Fixture,
    agents: Vec<Agent>,
    key: Key,
    machine: Credentials,
}

struct Agent {
    session: Credentials,
    binding: BrokerBinding,
}

fn id(value: &Value) -> &str {
    value["id"].as_str().expect("record id")
}

fn denied(result: Result<Value, ReadError>) -> &'static str {
    match result {
        Err(ReadError::Rule(code, _)) => code,
        Err(ReadError::Auth(error)) => panic!("component storage error: {error:?}"),
        Ok(_) => panic!("expected a work refusal"),
    }
}

impl Case {
    async fn new() -> Self {
        let fixture = Fixture::new().await;
        let key = Key::new();
        let mut approval = machine_approval(Permission::Write);
        let mut secondary = approval.workspaces[0].clone();
        secondary.project_id = OTHER_PROJECT.into();
        secondary.id = "secondary-root".into();
        secondary.root_ref = "secondary-root-ref".into();
        approval.workspaces.push(secondary);
        let target = key.target("authority-machine", KeyPurpose::MachineAttestation);
        let purpose = EnrollmentPurpose::MachineEnroll;
        let signed = sign_command(
            &fixture,
            "POST /v1/auth/machines/enrollments",
            None,
            &json!({"purpose":purpose,"target":target,"machine":approval}),
        )
        .await;
        let approved = fixture
            .service
            .approve_enrollment(
                &fixture.owner.access_token,
                signed.mutation(),
                target,
                Some(approval),
                purpose,
            )
            .await
            .unwrap()
            .1
            .unwrap();
        let machine = pair(&fixture.service, Audience::Machine, &approved, &key).await;
        let mut agents = Vec::new();
        for n in 0..5 {
            let mut binding = native_binding();
            binding.roles.insert("reviewer".into());
            binding.conversation = format!("authority-conversation-{n}");
            binding.native_installation = format!("authority-installation-{n}");
            if n == 4 {
                binding.workspace_id = "secondary-root".into();
                binding.root_ref = "secondary-root-ref".into();
            }
            let session = fixture.agent(&key, &machine, &binding).await;
            agents.push(Agent { session, binding });
        }
        for p in [PROJECT, OTHER_PROJECT] {
            let mut db = fixture.pool.begin().await.unwrap();
            sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
                .bind(p)
                .execute(&mut *db)
                .await
                .unwrap();
            sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Fixture')")
                .bind(p).execute(&mut *db).await.unwrap();
            sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
                SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','review','blocked','done']) WITH ORDINALITY s(name,position)")
                .bind(p).execute(&mut *db).await.unwrap();
            sqlx::query(
                "UPDATE checklist.projects SET agent_rule_changes='allowed',
                 details='{\"policy\":{\"lane_capacities\":{\"worker\":3}}}' WHERE id=$1",
            )
            .bind(p)
            .execute(&mut *db)
            .await
            .unwrap();
            db.commit().await.unwrap();
        }
        sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES($1)")
            .bind(NAMESPACE)
            .execute(&fixture.pool)
            .await
            .unwrap();
        Self {
            fixture,
            key,
            machine,
            agents,
        }
    }

    async fn ticket(&self, p: &str, task: &str, owner: bool, preferred: bool) {
        let preference = if preferred {
            json!({"kind":"agent","session_id":self.agents[1].session.issuer_id})
        } else if owner {
            json!("human")
        } else {
            Value::Null
        };
        sqlx::query(
            "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,
            readiness,assigned_owner,details) VALUES($1,$2,$2,1,'epic','queued',$2,'ready',$3,$4)",
        )
        .bind(p)
        .bind(task)
        .bind(owner)
        .bind(json!({"planned_assignee":preference,"acceptance_revision":1}))
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }

    async fn set_worker_lane_capacity(&self, units: i32) {
        sqlx::query(
            "UPDATE checklist.projects
             SET details=jsonb_set(details, '{policy,lane_capacities,worker}', to_jsonb($2::int))
             WHERE id=$1",
        )
        .bind(PROJECT)
        .bind(units)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }

    fn proof(&self, actor: usize, path: &str, alias: &str) -> VerifiedFiles {
        let agent = &self.agents[actor];
        let files = vec![FileScope {
            storage_id: NAMESPACE.into(),
            canonical_path: path.into(),
            declared_path: alias.into(),
            access: Access::Write,
        }];
        VerifiedFiles::from_verified_host(
            agent.binding.workspace_id.clone(),
            1,
            agent
                .binding
                .root_fingerprint
                .as_bytes()
                .try_into()
                .unwrap(),
            agent.session.issuer_id.clone(),
            agent.session.issuer_generation.parse().unwrap(),
            NAMESPACE,
            ROOT,
            files,
        )
        .unwrap()
    }

    async fn command(
        &self,
        actor: usize,
        p: &str,
        method: &str,
        args: Value,
        file: Option<&VerifiedFiles>,
    ) -> Result<Value, ReadError> {
        self.execute(actor, p, method, args, file)
            .await
            .map(|pair| pair.0)
    }

    async fn execute(
        &self,
        actor: usize,
        p: &str,
        method: &str,
        args: Value,
        file: Option<&VerifiedFiles>,
    ) -> Result<(Value, Duration), ReadError> {
        let mut db = self.fixture.pool.begin().await.unwrap();
        let agent = &self.agents[actor].session;
        let subject = Subject::Agent {
            session: &agent.issuer_id,
            principal: &agent.issuer_id,
            generation: agent.issuer_generation.parse().unwrap(),
        };
        sqlx::raw_sql("SET LOCAL statement_timeout='5s'; SET LOCAL lock_timeout='500ms'")
            .execute(&mut *db)
            .await
            .unwrap();
        let request_start = Instant::now();
        let prepared = authority::prepare(&mut db, method, p, &args, file).await?;
        let start = Instant::now(); // Existing storage and project locks held until COMMIT.
        let result = authority::apply(&mut db, &prepared, method, &args, subject, file).await;
        match result {
            Ok(outcome) => {
                let apply = start.elapsed();
                let commit_start = Instant::now();
                db.commit().await.unwrap();
                let held = start.elapsed();
                if args["task_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("sample-"))
                    && held > Duration::from_millis(100)
                {
                    println!(
                        "3C slow sample prepare_us={} apply_us={} commit_us={}",
                        start.duration_since(request_start).as_micros(),
                        apply.as_micros(),
                        commit_start.elapsed().as_micros()
                    );
                }
                Ok((outcome.outcome, held))
            }
            Err(error @ ReadError::Rule(..)) => {
                // The command journal can commit a refusal after the authority savepoint rolls back.
                db.commit().await.unwrap();
                Err(error)
            }
            Err(error) => {
                db.rollback().await.unwrap();
                Err(error)
            }
        }
    }

    async fn claim(
        &self,
        actor: usize,
        p: &str,
        task: &str,
        file: Option<&VerifiedFiles>,
    ) -> Result<Value, ReadError> {
        self.command(actor, p, "work_claim", claim_args(task), file)
            .await
    }

    async fn history(&self, task: &Value) -> Value {
        let mut db = self.fixture.pool.acquire().await.unwrap();
        authority::attempt_history(&mut db, PROJECT, id(task))
            .await
            .unwrap()
    }

    fn session(&self, index: usize) -> &str {
        &self.agents[index].session.issuer_id
    }

    async fn close(&self, proof: &NativeClosure<'_>) -> Result<Value, ReadError> {
        let mut db = self.fixture.pool.begin().await.unwrap();
        let preparation = authority::prepare_closure(&mut db, proof).await?;
        let result = authority::reconcile_closure(&mut db, &preparation, proof).await;
        match result {
            Ok(outcome) => {
                db.commit().await.unwrap();
                Ok(outcome.outcome)
            }
            Err(error) => {
                db.rollback().await.unwrap();
                Err(error)
            }
        }
    }
}

fn claim_args(task: &str) -> Value {
    json!({"task_id":task,"expected_revision":1})
}

fn holder(a: &Value) -> Value {
    json!({"attempt_id":a["id"],"claim_token":a["claim_token"]})
}

pub async fn claim_and_owner() -> Value {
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

pub async fn reservation() -> Value {
    let c = Case::new().await;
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
    assert!(
        VerifiedFiles::from_verified_host(
            "w".into(),
            1,
            [0; 32],
            "s".into(),
            1,
            NAMESPACE,
            ROOT,
            vec![FileScope {
                storage_id: NAMESPACE.into(),
                canonical_path: "/sharedness/x".into(),
                declared_path: "/shared/link".into(),
                access: Access::Write
            }]
        )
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

    // Simulate a collision and a retained inactive row. Neither is a conflict.
    sqlx::query("UPDATE checklist.reservations SET path_digest=(SELECT path_digest FROM checklist.reservations WHERE canonical_path='/shared/src')
       WHERE canonical_path='/shared/src-other'").execute(&c.fixture.pool).await.unwrap();
    assert_eq!(
        denied(c.claim(1, PROJECT, "exact", Some(&exact)).await),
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

pub async fn children() -> Value {
    let c = Case::new().await;
    c.ticket(PROJECT, "parent", false, false).await;
    let root = c.command(0,PROJECT,"work_claim",
        json!({"task_id":"parent","expected_revision":1,"lane_scopes":[{"lane_id":"worker","units":3}]}),
        Some(&c.proof(0,"/shared/tree","/shared/tree"))).await.unwrap();
    let offer = |child: usize, lane: i32| {
        let mut input = holder(&root);
        input["child_session_id"] = json!(c.session(child));
        input["lane_scopes"] = json!([{"lane_id":"worker","units":lane}]);
        input
    };
    let a = c
        .command(
            0,
            PROJECT,
            "work_delegate",
            offer(1, 2),
            Some(&c.proof(0, "/shared/tree/a", "/shared/tree/a")),
        )
        .await
        .unwrap();
    let b = c
        .command(
            1,
            PROJECT,
            "work_child_accept",
            json!({"delegation_id":id(&a)}),
            None,
        )
        .await
        .unwrap();
    let no = c
        .command(
            0,
            PROJECT,
            "work_delegate",
            offer(2, 1),
            Some(&c.proof(0, "/shared/tree/a/deep", "/shared/tree/a/deep")),
        )
        .await
        .unwrap();
    let overlap = denied(
        c.command(
            2,
            PROJECT,
            "work_child_accept",
            json!({"delegation_id":id(&no)}),
            None,
        )
        .await,
    );
    let no = c
        .command(
            0,
            PROJECT,
            "work_delegate",
            offer(2, 2),
            Some(&c.proof(0, "/shared/tree/b", "/shared/tree/b")),
        )
        .await
        .unwrap();
    let sibling_full = denied(
        c.command(
            2,
            PROJECT,
            "work_child_accept",
            json!({"delegation_id":id(&no)}),
            None,
        )
        .await,
    );
    let mut release = holder(&root);
    release["reason"] = json!("parents wait for children");
    let parent_release = denied(c.command(0, PROJECT, "work_release", release, None).await);
    let mut adjust = holder(&root);
    adjust["lane_scopes"] = json!([{"lane_id":"worker","units":1}]);
    assert_eq!(
        denied(
            c.command(0, PROJECT, "work_scope_adjust", adjust, None)
                .await
        ),
        "CHILD_WRITERS_ACTIVE"
    );
    let sibling_offer = c
        .command(0, PROJECT, "work_delegate", offer(2, 1), None)
        .await
        .unwrap();
    c.command(
        2,
        PROJECT,
        "work_child_accept",
        json!({"delegation_id":id(&sibling_offer)}),
        None,
    )
    .await
    .unwrap();
    let mut handoff = holder(&b);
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
    json!({"same_parent":b["parent_attempt_id"]==root["id"],"parent_kept":b["task"]["active_attempt_id"]==root["id"],
       "overlap":overlap,"sibling_full":sibling_full,"parent_release":parent_release,"child_release":ended["state"],
       "handoff_source":c.history(&b).await["state"],"handoff_units":replacement["lane_scopes"][0]["units"],
       "handoff_parent_kept":replacement["parent_attempt_id"]==root["id"] && replacement["task"]["active_attempt_id"]==root["id"]})
}

pub async fn transfer() -> Value {
    let c = Case::new().await;
    c.ticket(PROJECT, "transfer", false, false).await;
    let initial = c
        .command(
            0,
            PROJECT,
            "work_claim",
            json!({"task_id":"transfer","expected_revision":1,"lane_scopes":[{"lane_id":"worker","units":3}]}),
            Some(&c.proof(0, "/shared/transfer", "/shared/transfer")),
        )
        .await
        .unwrap();
    assert_eq!(
        denied(
            c.command(
                1,
                PROJECT,
                "work_takeover",
                json!({"task_id":"transfer","expected_revision":2}),
                None
            )
            .await
        ),
        "INVALID_INPUT"
    );
    let taken = c.command(1,PROJECT,"work_takeover",
        json!({"task_id":"transfer","expected_revision":2,"reason":"Earlier holder unavailable"}),None).await.unwrap();
    let mut check = holder(&initial);
    check["progress"] = json!("Late update");
    let old_token = denied(c.command(0, PROJECT, "work_checkpoint", check, None).await);
    let mut args = holder(&taken);
    args["target_session_id"] = json!(c.session(2));
    args["summary"] = json!("Ready to continue");
    let offer = c
        .command(1, PROJECT, "work_handoff_offer", args, None)
        .await
        .unwrap();
    let offer_retains = c.history(&taken).await["state"] == "active";
    let accept = json!({"offer_id":id(&offer)});
    assert_eq!(
        denied(
            c.command(3, PROJECT, "work_handoff_accept", accept.clone(), None)
                .await
        ),
        "STALE_CLAIM"
    );
    c.set_worker_lane_capacity(2).await;
    let handoff_refusal = denied(
        c.command(2, PROJECT, "work_handoff_accept", accept.clone(), None)
            .await,
    );
    let mut checkpoint = holder(&taken);
    checkpoint["progress"] = json!("Still holding the lane after refusal");
    let retained = c
        .command(1, PROJECT, "work_checkpoint", checkpoint, None)
        .await
        .unwrap();
    c.set_worker_lane_capacity(3).await;
    let accepted = c
        .command(2, PROJECT, "work_handoff_accept", accept, None)
        .await
        .unwrap();
    let delivered = &taken["takeover_notices"][0]["deliveries"][0];
    assert_eq!(c.history(&initial).await["state"], "taken_over");
    assert_eq!(accepted["handoff_context"], "Ready to continue");
    assert_eq!(accepted["file_scopes"][0]["path"], "/shared/transfer");
    json!({"new_holder":taken["session_id"]==c.session(1),"old_token":old_token,
       "holder_notice":delivered["recipient_session_id"]==c.session(0) && delivered["state"]=="queued",
       "offer_retains":offer_retains,"handoff_target":accepted["session_id"]==c.session(2),
       "handoff_source":c.history(&taken).await["state"],"handoff_refusal":handoff_refusal,
       "retained_units":retained["lane_scopes"][0]["units"],"handoff_units":accepted["lane_scopes"][0]["units"],
       "handoff_holder_kept":accepted["task"]["active_attempt_id"]==accepted["id"]})
}

pub async fn recovery() -> Value {
    let mut c = Case::new().await;
    c.ticket(PROJECT, "recovery", false, false).await;
    let first = c.claim(0, PROJECT, "recovery", None).await.unwrap();
    let refreshed = c
        .fixture
        .agent(&c.key, &c.machine, &c.agents[0].binding)
        .await;
    assert_ne!(
        refreshed.issuer_generation,
        c.agents[0].session.issuer_generation
    );
    c.agents[0].session = refreshed;
    let mut check = holder(&first);
    check["progress"] = json!("Old token");
    let stale = denied(c.command(0, PROJECT, "work_checkpoint", check, None).await);
    let mut recover = json!({"task_id":"recovery","expected_revision":2,
        "reason":"Verified stop","action":"confirm_stopped_revoke","attempt_id":id(&first)});
    let no_stop = denied(
        c.command(1, PROJECT, "work_recover", recover.clone(), None)
            .await,
    );
    recover["observation_refs"] = json!(["process-stop"]);
    recover["file_state_refs"] = json!(["inspected"]);
    let recovered = c
        .command(1, PROJECT, "work_recover", recover.clone(), None)
        .await
        .unwrap();
    recover["expected_revision"] = json!(3);
    let ended = denied(c.command(1, PROJECT, "work_recover", recover, None).await);
    assert_eq!(c.history(&first).await["state"], "revoked");
    sqlx::query("INSERT INTO checklist.historical_file_scopes(project_id,attempt_id,ordinal,canonical_path,declared_path,permission)
         VALUES($1,$2,0,'/unavailable/old-root/file','/unavailable/old-root/link','write')")
        .bind(PROJECT).bind(id(&first)).execute(&c.fixture.pool).await.unwrap();
    let history = c.history(&first).await;
    assert_eq!(
        history["file_scopes"][0]["path"],
        "/unavailable/old-root/file"
    );
    assert_eq!(
        history["file_scopes"][0]["declared_path"],
        "/unavailable/old-root/link"
    );
    json!({"stale_generation":stale,"no_stop":no_stop,"status":recovered["status_category"],"ended":ended})
}

pub async fn closure() -> Value {
    let c = Case::new().await;
    c.ticket(PROJECT, "close", false, false).await;
    let initial = c
        .claim(
            0,
            PROJECT,
            "close",
            Some(&c.proof(0, "/shared/closure", "/shared/closure")),
        )
        .await
        .unwrap();
    let agent = &c.agents[0];
    let mut proof = NativeClosure {
        project: PROJECT,
        session: c.session(0),
        generation: agent.session.issuer_generation.parse().unwrap(),
        installation: &agent.binding.native_installation,
        domain: &agent.binding.binding_scope,
        provider: &agent.binding.provider,
        process_state: "gone",
        registry_digest: Some("fixture-observation"),
        basis: ClosureBasis::ProcessAndRegistry {
            registry_state: "unknown",
        },
    };
    let unproven = denied(c.close(&proof).await);
    proof.basis = ClosureBasis::ProcessAndRegistry {
        registry_state: "absent",
    };
    sqlx::query("INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,parent_id,state,details)
        VALUES('source-run',$1,'close','source_execution',1,$2,'running','{}')")
        .bind(PROJECT).bind(id(&initial)).execute(&c.fixture.pool).await.unwrap();
    let held = c.close(&proof).await.unwrap();
    assert_eq!(held["pending_attempt_ids"], json!([id(&initial)]));
    let auth = c
        .fixture
        .service
        .authenticate(&agent.session.access_token, Audience::Agent)
        .await;
    assert!(
        auth.is_err(),
        "old generation access must stop before reservations are free"
    );
    sqlx::query("UPDATE checklist.workflow_records SET state='stopped' WHERE id='source-run'")
        .execute(&c.fixture.pool)
        .await
        .unwrap();
    let closed = c.close(&proof).await.unwrap();
    let category: (String, Option<String>) = sqlx::query_as(
        "SELECT status_id::text,active_attempt_id::text FROM checklist.tickets
        WHERE project_id=$1 AND id='close'",
    )
    .bind(PROJECT)
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap();
    let pickup = c
        .command(
            1,
            PROJECT,
            "work_claim",
            json!({"task_id":"close","expected_revision":3}),
            Some(&c.proof(1, "/shared/closure", "/shared/closure")),
        )
        .await
        .unwrap();
    assert!(
        c.close(&proof).await.unwrap()["released_attempt_ids"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    json!({"unproven":unproven,"ended":closed["state"]=="ended","released":closed["released_attempt_ids"]==json!([id(&initial)]),
        "queued":category==("queued".into(),None),"pickup":pickup["task"]["status_category"]})
}

pub async fn target_and_prerequisites() -> Value {
    let c = Case::new().await;
    for task in ["dependent", "prerequisite", "review-item", "wrong"] {
        c.ticket(PROJECT, task, false, false).await;
    }
    sqlx::query("INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state)
         VALUES($1,'prereq',1,'dependent','prerequisite','depends_on',true,'active')")
        .bind(PROJECT).execute(&c.fixture.pool).await.unwrap();
    let prerequisite = denied(c.claim(0, PROJECT, "dependent", None).await);
    sqlx::query(
        "UPDATE checklist.relations SET required=false WHERE project_id=$1 AND id='prereq'",
    )
    .bind(PROJECT)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    let ordering = c.claim(0, PROJECT, "dependent", None).await.unwrap();
    for (task, m, r) in [
        ("review-item", "target", "request"),
        ("wrong", "other-target", "other-request"),
    ] {
        sqlx::query("INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
            VALUES($1,$2,1,$3,sha256('fixture'),1,statement_timestamp())")
            .bind(PROJECT).bind(m).bind(task).execute(&c.fixture.pool).await.unwrap();
        sqlx::query("UPDATE checklist.tickets SET status_id='review',current_manifest_id=$3 WHERE project_id=$1 AND id=$2")
            .bind(PROJECT).bind(task).bind(m).execute(&c.fixture.pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
            VALUES($1,$2,1,$3,$4,'review','queued',statement_timestamp())")
            .bind(PROJECT).bind(r).bind(task).bind(m).execute(&c.fixture.pool).await.unwrap();
    }
    sqlx::query("INSERT INTO checklist.manifest_contributors(project_id,manifest_id,ordinal,session_id,snapshot)
        VALUES($1,'target',0,$2,'{}')").bind(PROJECT).bind(c.session(0)).execute(&c.fixture.pool).await.unwrap();
    let mut args = json!({"task_id":"review-item","expected_revision":1,"phase":"review","gate":"review",
        "target_manifest_id":"other-target","review_request_id":"other-request"});
    let target = denied(
        c.command(1, PROJECT, "work_claim", args.clone(), None)
            .await,
    );
    args["review_request_id"] = json!("request");
    args["target_manifest_id"] = json!("target");
    let contributor = denied(
        c.command(0, PROJECT, "work_claim", args.clone(), None)
            .await,
    );
    let review = c
        .command(1, PROJECT, "work_claim", args, None)
        .await
        .unwrap();
    json!({"required":prerequisite,"ordering_only":ordering["task"]["status_category"],
        "wrong_target":target,"contributor":contributor,"review":review["task"]["status_category"]})
}

pub async fn frozen() {
    let c = Case::new().await;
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
    let first = claim_args("frozen-one");
    let second = claim_args("frozen-two");
    let mut db = c.fixture.pool.begin().await.unwrap();
    let inputs = [(&first, Some(&root)), (&second, Some(&root))];
    let prepared = authority::prepare_frozen_batch(&mut db, PROJECT, &inputs)
        .await
        .unwrap();
    let mut attempts = Vec::new();
    for (((args, proof), prepared), attempt) in inputs
        .into_iter()
        .zip(prepared.iter())
        .zip(["first-original", "second-original"])
    {
        let actor = Subject::Agent {
            session: c.session(0),
            principal: c.session(0),
            generation: c.agents[0].session.issuer_generation.parse().unwrap(),
        };
        attempts.push(
            authority::apply_frozen_claim(
                &mut db,
                prepared,
                args,
                actor,
                proof,
                &FrozenClaim {
                    batch: "frozen",
                    digest: &digest,
                    attempt,
                },
            )
            .await
            .unwrap()
            .outcome,
        );
    }
    db.commit().await.unwrap();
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

pub async fn replay_and_fenced() {
    let c = Case::new().await;
    c.ticket(PROJECT, "replay", false, false).await;
    c.ticket(PROJECT, "fenced", false, false).await;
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
    checklist_store::projects::lock_project_work(&mut db, PROJECT)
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

pub async fn remap_and_owner() {
    use checklist_store::admission::{
        CommandOutcome, ReceiptBody, ReceiptOutcome, Terminal, TransactionWork,
    };
    let c = Case::new().await;
    c.ticket(PROJECT, "remapped", false, false).await;
    let mut status_writer = c.fixture.pool.begin().await.unwrap();
    checklist_store::projects::lock_project_work(&mut status_writer, PROJECT)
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
                    let prepared = authority::prepare(db, "work_claim", PROJECT, &args, None)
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

    fn store_error(error: ReadError) -> checklist_store::Error {
        match error {
            ReadError::Auth(error) => error.into(),
            ReadError::Rule(code, _) => panic!("unexpected signed owner refusal: {code}"),
        }
    }
}
