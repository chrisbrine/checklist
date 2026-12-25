use super::caching_fixture::MeasuredFixture;
use super::fixtures::PROJECT;
use super::seed;
use checklist_domain::media_authoring::sha256;
use checklist_store_media_authoring as media;
use serde_json::json;
use sqlx::PgConnection;

pub(super) const PARITY_CASES: [(usize, &str); 6] = [
    (33, "bad_basis"),
    (34, "no_proof"),
    (35, "attention"),
    (36, "bad_manifest_digest"),
    (37, "missing_original"),
    (38, "broken_borrow"),
];

pub(super) async fn seed_n_items(m: &MeasuredFixture, round_id: &str, count: usize) {
    let mut db = m.f.pool.begin().await.unwrap();
    let (def_id, type_id, ctx_id) = (
        format!("def-{round_id}"),
        format!("type-{round_id}"),
        format!("ctx-{round_id}"),
    );
    let (_, def) = seed::seed_type_and_def(
        &mut db,
        PROJECT,
        &type_id,
        &def_id,
        "Budget Type",
        seed::default_schema(&type_id),
    )
    .await;
    let ctx = insert_snapshot_ctx(&mut db, &ctx_id, round_id, &def_id).await;
    let mut pairs = Vec::new();
    for i in 0..count {
        pairs.push(seed_budget_item(&mut db, round_id, &def_id, &ctx_id, i).await);
    }
    let mut round = seed::rec(
        media::ROUND,
        round_id,
        json!({"type_id": type_id, "type_revision_id": def_id, "context_id": ctx_id, "title": round_id, "state": "open"}),
    );
    let refs: Vec<(&media::Record, &media::Record)> = pairs.iter().map(|(i, t)| (i, t)).collect();
    let man = seed::seed_inline_manifest(
        &mut db,
        &round,
        &def,
        &ctx,
        &format!("man-{round_id}"),
        &refs,
    )
    .await;
    round.body["manifest_id"] = json!(man.id());
    seed::insert(&mut db, &round).await;
    db.commit().await.unwrap();
}

pub(super) async fn insert_fox_target(
    db: &mut PgConnection,
    (tid, rid, iid, title): (&str, &str, &str, &str),
    (def_id, ctx_id, basis, b64): (&str, &str, &str, &str),
    cand_ids: &[String],
) -> media::Record {
    let tgt = seed::rec(
        media::TARGET,
        tid,
        json!({
            "round_id": rid, "item_id": iid, "title": title,
            "type_revision_id": def_id, "context_id": ctx_id, "publication_ready": true,
            "review_basis_signature": basis, "review_basis_base64": b64,
            "candidate_ids": cand_ids, "metadata": {"character": "Fox"}
        }),
    );
    seed::insert(db, &tgt).await;
    tgt
}

async fn seed_budget_item(
    db: &mut PgConnection,
    round_id: &str,
    def_id: &str,
    ctx_id: &str,
    i: usize,
) -> (media::Record, media::Record) {
    let (iid, tid, cid) = (
        format!("{round_id}-i-{i:03}"),
        format!("{round_id}-t-{i:03}"),
        format!("{round_id}-c-{i:03}"),
    );
    let oid = seed::seed_object(db, PROJECT, &tid, "f.png", 1).await;
    let cand = seed::candidate_record(
        PROJECT,
        round_id,
        &iid,
        &cid,
        json!([seed::slot_obj("take", oid, 1)]),
    );
    seed::insert(db, &cand).await;
    let (basis, b64) = seed::basis_pair(&format!("b-{tid}"));
    let title = format!("Item {i}");
    let tgt = insert_fox_target(
        db,
        (&tid, round_id, &iid, &title),
        (def_id, ctx_id, &basis, &b64),
        &[cid],
    )
    .await;
    let item = seed::rec(
        media::ITEM,
        &iid,
        json!({"round_id": round_id, "state": "published", "title": title, "order": i}),
    );
    seed::insert(db, &item).await;
    (item, tgt)
}

pub(super) async fn seed_examples_window_fixture(m: &MeasuredFixture) {
    let mut db = m.f.pool.begin().await.unwrap();
    let (_, def) = seed::seed_type_and_def(
        &mut db,
        PROJECT,
        "type-ex",
        "def-ex",
        "Ex Type",
        seed::default_schema("type-ex"),
    )
    .await;
    seed_display_round(&mut db, "r-disp", "type-ex", "def-ex", "i-disp").await;
    for idx in 0..64 {
        let mode = if idx == 32 || idx == 63 {
            "valid"
        } else {
            PARITY_CASES
                .iter()
                .find(|(p, _)| *p == idx)
                .map_or("bad_basis", |(_, m)| *m)
        };
        seed_example_candidate(&mut db, &def, idx, mode).await;
    }
    db.commit().await.unwrap();
}

pub(super) async fn insert_snapshot_ctx(
    db: &mut PgConnection,
    ctx_id: &str,
    round_id: &str,
    def_id: &str,
) -> media::Record {
    let ctx = seed::rec(
        media::CONTEXT,
        ctx_id,
        json!({"round_id": round_id, "type_revision_id": def_id, "kind": "snapshot", "source_ids": []}),
    );
    seed::insert(db, &ctx).await;
    ctx
}

pub(super) async fn seed_display_round(
    db: &mut PgConnection,
    round_id: &str,
    type_id: &str,
    def_id: &str,
    item_id: &str,
) {
    let ctx = insert_snapshot_ctx(db, &format!("ctx-{round_id}"), round_id, def_id).await;
    let tgt = seed::rec(
        media::TARGET,
        &format!("t-{item_id}"),
        json!({
            "round_id": round_id, "item_id": item_id, "title": "Display", "type_revision_id": def_id,
            "context_id": ctx.id(), "publication_ready": true, "candidate_ids": [],
            "metadata": {"character": "Fox"}
        }),
    );
    let item = seed::rec(
        media::ITEM,
        item_id,
        json!({"round_id": round_id, "draft_target_id": tgt.id(), "state": "draft"}),
    );
    let round = seed::rec(
        media::ROUND,
        round_id,
        json!({"type_id": type_id, "type_revision_id": def_id, "context_id": ctx.id(), "title": "Display", "state": "draft"}),
    );
    seed::insert(db, &tgt).await;
    seed::insert(db, &item).await;
    seed::insert(db, &round).await;
}

async fn seed_example_candidate(
    db: &mut PgConnection,
    def: &media::Record,
    idx: usize,
    mode: &str,
) {
    let (rid, iid, tid, did, cid) = (
        format!("xr-{idx:03}"),
        format!("xi-{idx:03}"),
        format!("xt-{idx:03}"),
        format!("xd-{idx:03}"),
        format!("xc-{idx:03}"),
    );
    let ctx = insert_snapshot_ctx(db, &format!("xctx-{idx:03}"), &rid, def.id()).await;
    let oid = if mode == "missing_original" {
        uuid::Uuid::new_v4()
    } else {
        seed::seed_object(db, PROJECT, &tid, "win.png", 1).await
    };
    let owner = if mode == "broken_borrow" { "other-item" } else { &iid };
    let slots = json!([seed::slot_obj("take", oid, 1)]);
    seed::insert(db, &seed::candidate_record(PROJECT, &rid, owner, &cid, slots)).await;
    let (real_basis, b64) = seed::basis_pair(&format!("ex-{idx}"));
    let basis = if mode == "bad_basis" { sha256(b"tampered") } else { real_basis };
    let title = format!("Example {idx}");
    let tgt = insert_fox_target(
        db,
        (&tid, &rid, &iid, &title),
        (def.id(), ctx.id(), &basis, &b64),
        std::slice::from_ref(&cid),
    )
    .await;
    let item = seed::rec(
        media::ITEM,
        &iid,
        json!({"round_id": rid, "state": "published", "last_decision_id": did}),
    );
    seed::insert(db, &item).await;
    finish_example_round(db, def, &ctx, (&item, &tgt), (&rid, &did, &cid, &basis, mode, idx)).await;
}

async fn finish_example_round(
    db: &mut PgConnection,
    def: &media::Record,
    ctx: &media::Record,
    (item, tgt): (&media::Record, &media::Record),
    (rid, did, cid, basis, mode, idx): (&str, &str, &str, &str, &str, usize),
) {
    let mut round = seed::rec(
        media::ROUND,
        rid,
        json!({
            "type_id": "type-ex", "type_revision_id": def.id(), "context_id": ctx.id(),
            "title": format!("Past {idx}"), "state": "closed",
            "attention_ids": if mode == "attention" { json!(["att-1"]) } else { json!([]) }
        }),
    );
    let mut man_body =
        checklist_store_media_decisions::build_manifest(&round, def, ctx, &[(item, tgt)]).unwrap();
    if mode == "bad_manifest_digest" {
        man_body["digest"] = json!(sha256(b"wrong-digest"));
    }
    let man = seed::rec(media::MANIFEST, &format!("xm-{idx:03}"), man_body);
    seed::insert(db, &man).await;
    round.body["manifest_id"] = json!(man.id());
    seed::insert(db, &round).await;
    let mut dec = seed::rec(
        "media_owner_decision",
        did,
        json!({
            "round_id": rid, "item_id": item.id(), "target_id": tgt.id(), "disposition": "accepted",
            "winner_id": cid, "manifest_id": man.id(), "manifest_digest": man.body["digest"],
            "review_basis_signature": basis
        }),
    );
    if mode == "no_proof" {
        dec.body["origin"] = json!("agent");
    }
    seed::insert(db, &dec).await;
}
