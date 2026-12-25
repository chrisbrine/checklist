use super::caching_fixture::MeasuredFixture;
use super::examples_seed::{insert_fox_target, insert_snapshot_ctx, seed_display_round};
use super::fixtures::PROJECT;
use super::seed;
use checklist_store_media_authoring as media;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn seed_heavy_fixture(m: &MeasuredFixture) {
    let mut db = m.f.pool.begin().await.unwrap();
    let (_, def1) = seed::seed_type_and_def(
        &mut db,
        PROJECT,
        "t-small",
        "d-small",
        "Small",
        seed::default_schema("t-small"),
    )
    .await;
    seed_display_round(&mut db, "rd-small", "t-small", "d-small", "id-small").await;
    seed_heavy_example(&mut db, &def1, "t-small", 0, (1, 1, 1, 0)).await;

    let (_, def8) = seed::seed_type_and_def(
        &mut db,
        PROJECT,
        "t-heavy",
        "d-heavy",
        "Heavy",
        seed::default_schema("t-heavy"),
    )
    .await;
    seed_display_round(&mut db, "rd-heavy", "t-heavy", "d-heavy", "id-heavy").await;
    for ex in 0..8 {
        seed_heavy_example(&mut db, &def8, "t-heavy", ex, (8, 8, 2048, 3)).await;
    }
    db.commit().await.unwrap();
}

async fn seed_heavy_example(
    db: &mut PgConnection,
    def: &media::Record,
    type_id: &str,
    ex: usize,
    (cands, files_per_cand, manifest_items, pred_depth): (usize, usize, usize, usize),
) {
    let (rid, iid, tid, did) = (
        format!("hr-{type_id}-{ex}"),
        format!("hi-{type_id}-{ex}-last"),
        format!("ht-{type_id}-{ex}"),
        format!("hd-{type_id}-{ex}"),
    );
    let ctx = insert_snapshot_ctx(db, &format!("hctx-{type_id}-{ex}"), &rid, def.id()).await;
    let cand_ids = seed_heavy_candidates(
        db,
        (&rid, &iid, &tid, type_id, ex),
        (cands, files_per_cand, pred_depth),
    )
    .await;
    let (pred_item, pred_target) =
        seed_predecessor_chain(db, def, type_id, ex, pred_depth, &cand_ids[0]).await;
    let (basis, b64) = seed::basis_pair(&format!("heavy-{type_id}-{ex}"));
    let title = format!("Heavy {ex}");
    let tgt = insert_fox_target(
        db,
        (&tid, &rid, &iid, &title),
        (def.id(), ctx.id(), &basis, &b64),
        &cand_ids,
    )
    .await;
    let mut item_json = json!({"round_id": rid, "state": "published", "last_decision_id": did});
    if let (Some(pi), Some(pt)) = (pred_item, pred_target) {
        item_json["predecessor_item_id"] = json!(pi);
        item_json["predecessor_target_id"] = json!(pt);
    }
    let item = seed::rec(media::ITEM, &iid, item_json);
    seed::insert(db, &item).await;
    finish_heavy_manifest(
        db,
        def,
        &ctx,
        (&item, &tgt),
        (type_id, ex, manifest_items, &cand_ids[0], &basis, &did),
    )
    .await;
}

async fn seed_heavy_candidates(
    db: &mut PgConnection,
    (rid, iid, tid, type_id, ex): (&str, &str, &str, &str, usize),
    (cands, files_per_cand, pred_depth): (usize, usize, usize),
) -> Vec<String> {
    let (owner_round, owner_item) = if pred_depth > 0 {
        (
            format!("pr-{type_id}-{ex}-0"),
            format!("pi-{type_id}-{ex}-0"),
        )
    } else {
        (rid.to_owned(), iid.to_owned())
    };
    let mut cand_ids = Vec::new();
    for c in 0..cands {
        let cid = format!("hc-{type_id}-{ex}-{c}");
        let names: Vec<String> = (0..files_per_cand)
            .map(|f| format!("c{c}f{f}.png"))
            .collect();
        let oids = seed::seed_objects_batch(db, PROJECT, tid, &names, 1).await;
        let slots: Vec<Value> = oids
            .into_iter()
            .map(|oid| seed::slot_obj("take", oid, 1))
            .collect();
        let (cr, ci) = if c == 0 {
            (owner_round.as_str(), owner_item.as_str())
        } else {
            (rid, iid)
        };
        let cand = seed::candidate_record(PROJECT, cr, ci, &cid, Value::Array(slots));
        seed::insert(db, &cand).await;
        cand_ids.push(cid);
    }
    cand_ids
}

async fn finish_heavy_manifest(
    db: &mut PgConnection,
    def: &media::Record,
    ctx: &media::Record,
    (item, tgt): (&media::Record, &media::Record),
    (type_id, ex, manifest_items, winner_id, basis, did): (&str, usize, usize, &str, &str, &str),
) {
    let rid = format!("hr-{type_id}-{ex}");
    let extra: Vec<(media::Record, media::Record)> = (0..manifest_items.saturating_sub(1))
        .map(|k| {
            let ei = seed::rec(
                media::ITEM,
                &format!("hi-{type_id}-{ex}-a{k:04}"),
                json!({"round_id": rid, "state": "published"}),
            );
            let (eb, eb64) = seed::basis_pair(&format!("ex-pad-{type_id}-{ex}-{k}"));
            let et = seed::rec(
                media::TARGET,
                &format!("ht-{type_id}-{ex}-a{k:04}"),
                json!({"round_id": rid, "item_id": ei.id(), "type_revision_id": def.id(), "context_id": ctx.id(), "publication_ready": true, "review_basis_signature": eb, "review_basis_base64": eb64}),
            );
            (ei, et)
        })
        .collect();
    let mut round = seed::rec(
        media::ROUND,
        &rid,
        json!({"type_id": type_id, "type_revision_id": def.id(), "context_id": ctx.id(), "title": rid, "state": "closed"}),
    );
    let mut pairs: Vec<(&media::Record, &media::Record)> =
        extra.iter().map(|(i, t)| (i, t)).collect();
    pairs.push((item, tgt));
    let man = if manifest_items > 1 {
        seed::seed_paged_manifest(db, &round, def, ctx, &format!("hm-{type_id}-{ex}"), &pairs)
            .await
    } else {
        seed::seed_inline_manifest(db, &round, def, ctx, &format!("hm-{type_id}-{ex}"), &pairs)
            .await
    };
    round.body["manifest_id"] = json!(man.id());
    seed::insert(db, &round).await;
    let dec = seed::rec(
        "media_owner_decision",
        did,
        json!({"round_id": rid, "item_id": item.id(), "target_id": tgt.id(), "disposition": "accepted", "winner_id": winner_id, "manifest_id": man.id(), "manifest_digest": man.body["digest"], "review_basis_signature": basis}),
    );
    seed::insert(db, &dec).await;
}

async fn seed_predecessor_chain(
    db: &mut PgConnection,
    def: &media::Record,
    type_id: &str,
    ex: usize,
    depth: usize,
    borrowed_cand: &str,
) -> (Option<String>, Option<String>) {
    let mut prev: Option<(String, String)> = None;
    for step in 0..depth {
        let (pr, pi, pt) = (
            format!("pr-{type_id}-{ex}-{step}"),
            format!("pi-{type_id}-{ex}-{step}"),
            format!("pt-{type_id}-{ex}-{step}"),
        );
        let mut ij = json!({"round_id": pr, "state": "published"});
        if let Some((old_i, old_t)) = prev {
            ij["predecessor_item_id"] = json!(old_i);
            ij["predecessor_target_id"] = json!(old_t);
        }
        let item = seed::rec(media::ITEM, &pi, ij);
        let tgt = seed::rec(
            media::TARGET,
            &pt,
            json!({"round_id": pr, "item_id": pi, "type_revision_id": def.id(), "candidate_ids": [borrowed_cand]}),
        );
        seed::insert(db, &item).await;
        seed::insert(db, &tgt).await;
        prev = Some((pi, pt));
    }
    prev.map_or((None, None), |(i, t)| (Some(i), Some(t)))
}
