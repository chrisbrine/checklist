use super::*;
use checklist_store_core::{Identity, InitialMode, initialize, migrate};
use serde_json::{Value, json};

const READY: &str = "moved-\u{e9}";
const ARCHIVED: &str = "moved-archive";
const OTHER_READY: &str = "moved-other";

fn input() -> Value {
    json!({
        "server_id": "0b897c58-1412-46a0-9d82-bc0dd41b7225",
        "incarnation": "d454c1ac-fb98-497c-9168-1ffe04e38396",
        "owner_principal": "fixture-owner",
        "owner_device": "fixture-device",
        "owner_generation": 2,
        "owner_key_fingerprint": Digest::hash(&[42; 65]),
        "projects": [{"project_id": READY}, {"project_id": "moved-e\u{301}"}],
    })
}

fn parse(input: &Value) -> Result<Plan, Box<dyn Error>> {
    let bytes = serde_json::to_vec(input)?;
    Plan::parse(&bytes, OsStr::new(&Digest::hash(&bytes).to_string()))
}

#[test]
fn plan_pins_exact_bytes_and_distinct_project_ids() {
    let input = input();
    let plan = parse(&input).unwrap();
    assert_eq!(plan.projects[0].project_id, READY);
    assert_ne!(plan.projects[1].project_id, READY);
    let bytes = serde_json::to_vec(&input).unwrap();
    let digest = Digest::hash(&bytes);
    let mut amended = input;
    amended["projects"][0]["project_id"] = json!("sibling");
    let bytes = serde_json::to_vec(&amended).unwrap();
    assert!(Plan::parse(&bytes, OsStr::new(&digest.to_string())).is_err());
    assert!(protected_plan(Path::new("/tmp/wrong-plan.json"), PLAN_PATH).is_err());
}

#[test]
fn plan_refuses_ambiguous_or_invalid_scope() {
    for (field, value) in [
        ("server_id", json!(Uuid::nil())),
        ("incarnation", json!(Uuid::nil())),
        ("owner_principal", json!("")),
        ("owner_device", json!("")),
        ("owner_generation", json!(0)),
        ("owner_key_fingerprint", json!("00".repeat(32))),
        ("projects", json!([])),
        ("projects", json!([{"project_id": ""}])),
        (
            "projects",
            json!([{"project_id": READY}, {"project_id": READY}]),
        ),
        (
            "projects",
            json!([{"project_id": READY, "revoked_generation": -1}]),
        ),
        (
            "projects",
            json!([{"project_id": READY, "issuer_id": "other"}]),
        ),
        ("all_projects", json!(true)),
    ] {
        let mut plan = input();
        plan[field] = value;
        assert!(parse(&plan).is_err(), "{field}");
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn grants_retry_and_revocation_keep_generation_fenced(pool: PgPool) {
    let mut plan = parse(&input()).unwrap();
    seed(&pool, &plan).await;
    let project = &plan.projects[0];
    let (first, second) = tokio::join!(apply(&pool, &plan, project), apply(&pool, &plan, project));
    let outcomes = BTreeSet::from([first.unwrap(), second.unwrap()]);
    assert_eq!(outcomes, BTreeSet::from(["granted", "already_granted"]));
    assert_eq!(read_grant(&pool).await, Some((2, false)));

    revoke(&pool).await;
    assert!(apply(&pool, &plan, project).await.is_err());
    assert_eq!(read_grant(&pool).await, Some((3, true)));
    plan.projects[0].revoked_generation = Some(3);
    let project = &plan.projects[0];
    assert_eq!(apply(&pool, &plan, project).await.unwrap(), "granted");
    assert_eq!(
        apply(&pool, &plan, project).await.unwrap(),
        "already_granted"
    );
    assert_eq!(read_grant(&pool).await, Some((4, false)));
    revoke(&pool).await;
    assert!(apply(&pool, &plan, project).await.is_err());
    assert_eq!(read_grant(&pool).await, Some((5, true)));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn wrong_owner_installation_project_and_revoked_device_refuse(pool: PgPool) {
    let mut plan = parse(&input()).unwrap();
    seed(&pool, &plan).await;
    assert!(apply(&pool, &plan, &plan.projects[1]).await.is_err());
    assert!(
        apply(
            &pool,
            &plan,
            &Project {
                project_id: ARCHIVED.into(),
                revoked_generation: None,
            }
        )
        .await
        .is_err()
    );
    for (field, wrong) in [
        ("server_id", json!(Uuid::new_v4())),
        ("incarnation", json!(Uuid::new_v4())),
        ("owner_principal", json!("other-principal")),
        ("owner_device", json!("other-device")),
        ("owner_generation", json!(3)),
        ("owner_key_fingerprint", json!("fe".repeat(32))),
    ] {
        let mut input = input();
        input[field] = wrong;
        let invalid = parse(&input).unwrap();
        assert!(
            apply(&pool, &invalid, &invalid.projects[0]).await.is_err(),
            "{field}"
        );
    }
    sqlx::query("UPDATE checklist.issuer_bindings SET revoked_at=clock_timestamp()")
        .execute(&pool)
        .await
        .unwrap();
    assert!(apply(&pool, &plan, &plan.projects[0]).await.is_err());
    assert_eq!(read_grant(&pool).await, None);

    sqlx::raw_sql(
        "UPDATE checklist.issuer_bindings SET revoked_at=NULL;
        UPDATE checklist.promotion_boundary SET semantic_write_seen=false",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(apply(&pool, &plan, &plan.projects[0]).await.is_err());
    assert_eq!(read_grant(&pool).await, None);
    sqlx::query("UPDATE checklist.promotion_boundary SET semantic_write_seen=true")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        apply(&pool, &plan, &plan.projects[0]).await.unwrap(),
        "granted"
    );
    plan.projects[0].project_id = ARCHIVED.into();
    assert!(apply(&pool, &plan, &plan.projects[0]).await.is_err());
    assert_eq!(read_grant(&pool).await, Some((2, false)));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn multi_project_run_commits_valid_entries_around_a_refusal(pool: PgPool) {
    let mut plan = parse(&input()).unwrap();
    seed(&pool, &plan).await;
    plan.projects.push(Project {
        project_id: OTHER_READY.into(),
        revoked_generation: None,
    });
    assert!(run_projects(&pool, &plan).await.is_err());
    assert_eq!(read_grant(&pool).await, Some((2, false)));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.project_grants")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 2);
}

async fn seed(pool: &PgPool, plan: &Plan) {
    migrate(pool, checklist_store_migrations::migrator())
        .await
        .unwrap();
    initialize(
        pool,
        Identity {
            server_id: plan.server_id,
            incarnation: plan.incarnation,
        },
        InitialMode::Writable,
    )
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.promotion_boundary
        (source_snapshot_id,source_fence_id,target_incarnation,promoted_at,semantic_write_seen)
        VALUES ($1,$2,$3,clock_timestamp(),true)",
    )
    .bind([1u8; 32].as_slice())
    .bind(Uuid::new_v4())
    .bind(plan.incarnation)
    .execute(&mut *tx)
    .await
    .unwrap();
    seed_owner(&mut tx, &plan.owner()).await;
    for (project, archived) in [(READY, false), (ARCHIVED, true), (OTHER_READY, false)] {
        sqlx::query("INSERT INTO checklist.projects
            (id,revision,name,key_prefix,archived,agent_rule_changes,policy_revision,taxonomy_revision,
             settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
            VALUES ($1,1,'Fixture','FX',$2,'allowed',1,1,1,1,30,1,1,1)")
            .bind(project).bind(archived).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
}

async fn seed_owner(db: &mut PgConnection, owner: &OwnerScope<'_>) {
    let key = [42u8; 65];
    sqlx::query(
        "INSERT INTO checklist.identity_owner_state (principal,recovery_public_key,initialized)
        VALUES ($1,$2,true)",
    )
    .bind(owner.principal)
    .bind(key.as_slice())
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.issuer_bindings
        (id,principal,kind,generation,public_key,created_at) VALUES ($1,$2,'owner_device',$3,$4,now())")
        .bind(owner.device).bind(owner.principal).bind(owner.generation).bind(key.as_slice())
        .execute(&mut *db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.issuer_keys (issuer_id,generation,purpose,public_key,fingerprint)
        VALUES ($1,$2,'owner_signing',$3,$4)",
    )
    .bind(owner.device)
    .bind(owner.generation)
    .bind(key.as_slice())
    .bind(owner.fingerprint.as_bytes())
    .execute(db)
    .await
    .unwrap();
}

async fn revoke(pool: &PgPool) {
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1, revoked_at=clock_timestamp()",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn read_grant(pool: &PgPool) -> Option<(i64, bool)> {
    sqlx::query_as(
        "SELECT generation::bigint,revoked_at IS NOT NULL
        FROM checklist.project_grants WHERE project_id=$1",
    )
    .bind(READY)
    .fetch_optional(pool)
    .await
    .unwrap()
}
