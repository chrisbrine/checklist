use super::fixtures::{Fixture, PROJECT};
use super::seed;
use checklist_store_media_authoring as media;
use serde_json::json;
use sqlx::PgConnection;

pub(super) async fn seed_core_scenario(f: &Fixture) {
    let mut db = f.pool.begin().await.unwrap();
    let long_title = "T".repeat(2000);
    let mut schema = seed::default_schema("type-main");
    schema["slots"][0]["label"] = json!("L".repeat(256));
    let (_, def) = seed::seed_type_and_def(
        &mut db,
        PROJECT,
        "type-main",
        "def-main",
        &long_title,
        schema,
    )
    .await;
    let ctx = seed::rec(
        media::CONTEXT,
        "ctx-r1",
        json!({"round_id": "r-1", "type_revision_id": "def-main", "kind": "snapshot", "source_ids": []}),
    );
    seed::insert(&mut db, &ctx).await;

    let (i1, t1, b1) = seed_core_item(&mut db, &long_title).await;
    seed_core_suggestions(&mut db, &b1).await;

    let mut r1 = seed::rec(
        media::ROUND,
        "r-1",
        json!({"type_id": "type-main", "type_revision_id": "def-main", "context_id": "ctx-r1", "title": long_title, "state": "open", "task_id": "t-link"}),
    );
    let m1 = seed::seed_inline_manifest(&mut db, &r1, &def, &ctx, "m-r1", &[(&i1, &t1)]).await;
    r1.body["manifest_id"] = json!(m1.id());
    seed::insert(&mut db, &r1).await;

    seed_past_example_and_deleting(&mut db, &def).await;
    db.commit().await.unwrap();
}

async fn seed_core_item(
    db: &mut PgConnection,
    long_title: &str,
) -> (media::Record, media::Record, String) {
    let oid1 = seed::seed_object(db, PROJECT, "t-i1", "take1.png", 1).await;
    let oid2 = seed::seed_object(db, PROJECT, "t-i1", "take2.png", 1).await;
    let c1 = seed::candidate_record(
        PROJECT,
        "r-1",
        "i-1",
        "c-1",
        json!([seed::slot_obj("take", oid1, 1), {"slot_id": "notes", "text": "hello world"}]),
    );
    let c2 = seed::candidate_record(
        PROJECT,
        "r-1",
        "i-1",
        "c-2",
        json!([seed::slot_obj("take", oid2, 1)]),
    );
    let (b1, b1_64) = seed::basis_pair("core-i1");
    let t1 = seed::rec(
        media::TARGET,
        "t-i1",
        json!({
            "round_id": "r-1", "item_id": "i-1", "title": long_title, "type_revision_id": "def-main",
            "context_id": "ctx-r1", "publication_ready": true, "review_basis_signature": b1,
            "review_basis_base64": b1_64, "candidate_ids": ["c-1", "c-2"],
            "metadata": {"character": "Fox", "direction": "N", "a,b": "match-me", "hint": "Keep ears"},
            "internal_seq": 999
        }),
    );
    let i1 = seed::rec(
        media::ITEM,
        "i-1",
        json!({"round_id": "r-1", "state": "published", "title": "Item 1", "order": 1, "task_id": "t-link"}),
    );
    seed::insert(db, &c1).await;
    seed::insert(db, &c2).await;
    seed::insert(db, &t1).await;
    seed::insert(db, &i1).await;
    (i1, t1, b1)
}

async fn seed_core_suggestions(db: &mut PgConnection, basis: &str) {
    let entries = [
        (
            "sug-4",
            "2026-12-25T10:04:00Z",
            "accepted",
            Some("c-2"),
            "agent",
            "Pick B",
        ),
        (
            "sug-3",
            "2026-12-25T10:03:00Z",
            "accepted",
            Some("c-1"),
            "agent",
            "Pick A",
        ),
        (
            "sug-2",
            "2026-12-25T10:02:00Z",
            "excluded",
            None,
            "agent",
            "Maybe skip",
        ),
        (
            "sug-1",
            "2026-12-25T10:01:00Z",
            "needs_look",
            None,
            "check",
            "Check frame",
        ),
    ];
    for (sid, ts, disp, winner, src, note) in entries {
        let sug = seed::rec(
            media::SUGGESTION,
            sid,
            json!({
                "round_id": "r-1", "item_id": "i-1", "target_id": "t-i1", "target_phase": "published",
                "disposition": disp, "winner_id": winner, "source": src, "note": note,
                "review_basis_signature": basis, "candidate_ids": ["c-1", "c-2"], "created_at": ts
            }),
        );
        seed::insert(db, &sug).await;
    }
}

async fn seed_past_example_and_deleting(db: &mut PgConnection, def: &media::Record) {
    let ctx2 = seed::rec(
        media::CONTEXT,
        "ctx-r2",
        json!({"round_id": "r-2", "type_revision_id": "def-main", "kind": "snapshot", "source_ids": []}),
    );
    seed::insert(db, &ctx2).await;
    let oid = seed::seed_object(db, PROJECT, "t-r2", "ex.png", 1).await;
    let c = seed::candidate_record(
        PROJECT,
        "r-2",
        "i-2",
        "c-r2",
        json!([seed::slot_obj("take", oid, 1)]),
    );
    let (b2, b2_64) = seed::basis_pair("core-r2");
    let t2 = seed::rec(
        media::TARGET,
        "t-r2",
        json!({
            "round_id": "r-2", "item_id": "i-2", "title": "Past Fox", "type_revision_id": "def-main",
            "context_id": "ctx-r2", "publication_ready": true, "review_basis_signature": b2,
            "review_basis_base64": b2_64, "candidate_ids": ["c-r2"],
            "metadata": {"character": "Fox", "a,b": "match-me"}
        }),
    );
    let i2 = seed::rec(
        media::ITEM,
        "i-2",
        json!({"round_id": "r-2", "state": "published", "last_decision_id": "d-r2"}),
    );
    seed::insert(db, &c).await;
    seed::insert(db, &t2).await;
    seed::insert(db, &i2).await;
    let mut r2 = seed::rec(
        media::ROUND,
        "r-2",
        json!({"type_id": "type-main", "type_revision_id": "def-main", "context_id": "ctx-r2", "title": "Past", "state": "closed"}),
    );
    let m2 = seed::seed_inline_manifest(db, &r2, def, &ctx2, "m-r2", &[(&i2, &t2)]).await;
    r2.body["manifest_id"] = json!(m2.id());
    seed::insert(db, &r2).await;
    let d2 = seed::rec(
        "media_owner_decision",
        "d-r2",
        json!({"round_id": "r-2", "item_id": "i-2", "target_id": "t-r2", "disposition": "accepted", "winner_id": "c-r2", "manifest_id": m2.id(), "manifest_digest": m2.body["digest"], "review_basis_signature": b2}),
    );
    seed::insert(db, &d2).await;
    let deleting = seed::rec(
        media::ROUND,
        "r-deleting",
        json!({"type_id": "type-main", "type_revision_id": "def-main", "context_id": "ctx-r2", "title": "Deleting", "state": "deleting"}),
    );
    seed::insert(db, &deleting).await;
}
