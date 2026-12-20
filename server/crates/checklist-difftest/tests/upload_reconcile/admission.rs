//! CL-784 review B1: while the store refuses writes, a reconcile turn writes nothing, not
//! even a copy fence; the next turn settles once the fence lifts.

use crate::cases::{Left, Stop, assert_published, left};
use crate::fixture::Env;
use checklist_object_operations::versions::Kind;
use checklist_store_core::{Identity, Primary, begin_exclusive};
use uuid::Uuid;

/// One store state that refuses writes, how to lift it, and the refusals a turn logs.
struct Fence {
    name: &'static str,
    on: &'static str,
    off: &'static str,
    codes: &'static [&'static str],
}

const WRITABLE: &str = "UPDATE checklist.installation SET admission_mode='writable'";
const FENCED: &[&str] = &["STORE_FENCED"];

const STORE_FENCES: [Fence; 5] = [
    Fence {
        name: "read_only",
        on: "UPDATE checklist.installation SET admission_mode='read_only'",
        off: WRITABLE,
        codes: FENCED,
    },
    Fence {
        name: "importing",
        on: "UPDATE checklist.installation SET admission_mode='importing'",
        off: WRITABLE,
        codes: FENCED,
    },
    Fence {
        name: "fenced",
        on: "UPDATE checklist.installation SET admission_mode='fenced'",
        off: WRITABLE,
        codes: FENCED,
    },
    Fence {
        name: "promotion_boundary",
        on: "INSERT INTO checklist.promotion_boundary(source_snapshot_id,source_fence_id,
             target_incarnation) VALUES (sha256('fixture'::bytea),gen_random_uuid(),gen_random_uuid())",
        off: "UPDATE checklist.promotion_boundary SET promoted_at=clock_timestamp()",
        codes: FENCED,
    },
    // Rows reserved under another incarnation are no candidates at all.
    Fence {
        name: "upload_incarnation",
        on: "UPDATE checklist.uploads SET incarnation=gen_random_uuid() WHERE state='copying'
             OR state='copy_dispatched'",
        off: "UPDATE checklist.uploads SET incarnation=(SELECT incarnation FROM
             checklist.installation) WHERE state='copying' OR state='copy_dispatched'",
        codes: &[],
    },
];

/// A dispatched upload that would publish, and a copying one that would be dispatched.
struct Pair {
    copied: Left,
    copying: Left,
}

async fn pair(env: &Env, name: &str) -> Pair {
    let copied = format!("{name} copied");
    let copying = format!("{name} copying");
    Pair {
        copied: left(env, Kind::Attachment, copied.as_bytes(), Stop::Copied).await,
        copying: left(env, Kind::Attachment, copying.as_bytes(), Stop::Copying).await,
    }
}

/// Every row a settlement could write: the event head, receipts, attachments and each
/// upload and object with its revision.
async fn footprint(env: &Env) -> String {
    let sql = "SELECT concat_ws('|', (SELECT event_head FROM checklist.installation),
        (SELECT count(*) FROM checklist.internal_receipts WHERE family='upload_cleanup'),
        (SELECT count(*) FROM checklist.attachments),
        (SELECT string_agg(concat_ws(':',u.id,u.state,u.revision,o.state,o.revision),','
            ORDER BY u.id) FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id))";
    sqlx::query_scalar(sql).fetch_one(env.pool()).await.unwrap()
}

async fn run(env: &Env, sql: &str) {
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(env.pool())
        .await
        .unwrap();
}

/// A turn on `primary` settles nothing and writes nothing, Garage included.
async fn writes_nothing(env: &Env, primary: &Primary, found: &Pair, codes: &[&str], name: &str) {
    let before = footprint(env).await;
    let (settled, refused) = env.turn(primary).await;
    assert_eq!(settled, 0, "{name}: nothing settles");
    assert_eq!(refused, codes, "{name}: refusals");
    assert_eq!(footprint(env).await, before, "{name}: nothing written");
    let copied = env.destination_present(&found.copying.upload).await;
    assert!(!copied, "{name}: no copy fence and no Garage write");
}

/// Once the fence lifts, the next turn settles both: the copied upload publishes after its
/// read-back and the copying one is dispatched once and published.
async fn settles_once_lifted(env: &Env, primary: &Primary, found: &Pair, name: &str) {
    let (settled, refused) = env.turn(primary).await;
    assert!(
        refused.is_empty(),
        "{name}: lifted, yet refused {refused:?}"
    );
    assert_eq!(settled, 2, "{name}: settles once lifted");
    assert_published(env, &found.copied).await;
    assert_published(env, &found.copying).await;
}

/// A fenced, read-only, importing or unpromoted store, or rows of another incarnation.
pub(crate) async fn store_fences_write_nothing_until_lifted() {
    let env = Env::new().await;
    for fence in &STORE_FENCES {
        let found = pair(&env, fence.name).await;
        run(&env, fence.on).await;
        writes_nothing(&env, env.primary(), &found, fence.codes, fence.name).await;
        run(&env, fence.off).await;
        settles_once_lifted(&env, env.primary(), &found, fence.name).await;
    }
}

/// Maintenance holds the exclusive admission fence (a backup or upgrade).
async fn held_maintenance_fence(env: &Env) {
    let found = pair(env, "held").await;
    let hold = begin_exclusive(env.pool()).await.unwrap();
    writes_nothing(env, env.primary(), &found, &["STORE_UNAVAILABLE"], "held").await;
    hold.rollback().await.unwrap();
    settles_once_lifted(env, env.primary(), &found, "held").await;
}

/// The primary answers with another incarnation than the service verified.
async fn changed_incarnation(env: &Env) {
    let found = pair(env, "incarnation").await;
    let verified = env.fixture.store.identity();
    let other = Identity {
        server_id: verified.server_id,
        incarnation: Uuid::new_v4(),
    };
    let stranger = Primary::for_verified_primary(env.pool().clone(), other);
    let codes = ["STORE_CONTINUITY_UNPROVED"];
    writes_nothing(env, &stranger, &found, &codes, "incarnation").await;
    settles_once_lifted(env, env.primary(), &found, "incarnation").await;
}

/// The primary guard blocked the service's primary: no turn writes again on it.
async fn blocked_primary(env: &Env) {
    let found = pair(env, "blocked").await;
    env.fixture.store.block_primary();
    writes_nothing(env, env.primary(), &found, FENCED, "blocked").await;
    let identity = env.fixture.store.identity();
    let recovered = Primary::for_verified_primary(env.pool().clone(), identity);
    settles_once_lifted(env, &recovered, &found, "blocked").await;
}

/// The maintenance fence, a changed incarnation and a blocked primary (last: it stays
/// blocked for this store).
pub(crate) async fn primary_fences_write_nothing_until_lifted() {
    let env = Env::new().await;
    held_maintenance_fence(&env).await;
    changed_incarnation(&env).await;
    blocked_primary(&env).await;
}
