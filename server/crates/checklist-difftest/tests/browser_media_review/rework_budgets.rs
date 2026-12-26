//! CL-893 Rework Round 2 budget, 65-hop, escape-text, and window edge regressions (Findings 5, 7, 8, 9).

use super::caching_fixture::MeasuredFixture;
use super::examples_and_budgets::read_owner as read_real;
use super::examples_seed::{insert_fox_target, insert_snapshot_ctx, seed_display_round};
use super::fixtures::PROJECT;
use super::seed;
use checklist_store_media_authoring as media;
use checklist_store_media_decisions::approved_example;
use checklist_store_runtime::identity::browser_protocol::ReadKind;
use serde_json::json;
use sqlx::PgConnection;
use std::slice;

pub(super) async fn run_rework_budgets() {
    let m = MeasuredFixture::new().await;
    check_batched_retained_draft_readiness(&m).await;
    check_65_hop_and_cycle_parity(&m).await;
    check_examples_edge_windows(&m).await;
}

async fn check_batched_retained_draft_readiness(m: &MeasuredFixture) {
    seed_retained_draft_round(m, "type-dr1", "rd-dr1", 1).await;
    seed_retained_draft_round(m, "type-dr50", "rd-dr50", 50).await;

    let _ = read_real(m, ReadKind::MediaRounds, None, None, Some("type_id=type-dr1&state=draft")).await;
    m.proxy.counts.reset();
    let r1 = read_real(m, ReadKind::MediaRounds, None, None, Some("type_id=type-dr1&state=draft")).await;
    let stmts_r1 = m.proxy.counts.statements();
    assert_eq!(r1["data"]["rows"][0]["waiting_count"], "1");

    m.proxy.counts.reset();
    let r50 = read_real(m, ReadKind::MediaRounds, None, None, Some("type_id=type-dr50&state=draft")).await;
    let stmts_r50 = m.proxy.counts.statements();
    assert_eq!(r50["data"]["rows"][0]["waiting_count"], "25");
    assert_eq!(stmts_r1, stmts_r50, "MediaRounds retained Draft statements must be constant");

    let _ = read_real(m, ReadKind::MediaRoundHeader, Some("rd-dr1"), None, None).await;
    m.proxy.counts.reset();
    let h1 = read_real(m, ReadKind::MediaRoundHeader, Some("rd-dr1"), None, None).await;
    let stmts_h1 = m.proxy.counts.statements();
    assert_eq!(h1["data"]["item"]["summary"]["waiting_count"], "1");

    m.proxy.counts.reset();
    let h50 = read_real(m, ReadKind::MediaRoundHeader, Some("rd-dr50"), None, None).await;
    let stmts_h50 = m.proxy.counts.statements();
    assert_eq!(h50["data"]["item"]["summary"]["waiting_count"], "25");
    eprintln!(
        "BUDGET RetainedDraft: rounds(1={stmts_r1},50={stmts_r50}) header(1={stmts_h1},50={stmts_h50})"
    );
    assert_eq!(stmts_h1, stmts_h50, "MediaRoundHeader retained Draft statements must be constant");
}

async fn seed_retained_draft_round(m: &MeasuredFixture, type_id: &str, round_id: &str, n: usize) {
    let mut db = m.f.pool.begin().await.unwrap();
    let old_def_id = format!("def-old-{type_id}");
    let new_def_id = format!("def-new-{type_id}");
    let schema = json!({
        "schema_version": 1,
        "id": type_id,
        "name": type_id,
        "layout": {"kind": "text_compare", "review_in_draft": true, "primary_slot_id": "notes"},
        "slots": [{"id": "notes", "label": "Script", "kind": "text", "required": true}],
        "fields": [{"id": "character", "label": "Character", "kind": "choice", "choices": ["Fox", "Bear"], "required": true}]
    });
    seed::seed_type_and_def(&mut db, PROJECT, type_id, &new_def_id, type_id, schema.clone()).await;
    let old_def = seed::rec(
        media::DEFINITION,
        &old_def_id,
        json!({"type_id": type_id, "rubric": "Old rubric", "schema": schema}),
    );
    seed::insert(&mut db, &old_def).await;
    let ctx = insert_snapshot_ctx(&mut db, &format!("ctx-{round_id}"), round_id, &new_def_id).await;
    let round = seed::rec(
        media::ROUND,
        round_id,
        json!({"type_id": type_id, "type_revision_id": new_def_id, "context_id": ctx.id(), "title": round_id, "state": "draft"}),
    );
    seed::insert(&mut db, &round).await;

    for i in 0..n {
        let (iid, tid, cid) = (format!("di-{round_id}-{i:02}"), format!("dt-{round_id}-{i:02}"), format!("dc-{round_id}-{i:02}"));
        let ready_item = i % 2 == 0;
        let meta = if ready_item { json!({"character": "Fox"}) } else { json!({}) };
        let cand = seed::candidate_record(
            PROJECT,
            round_id,
            &iid,
            &cid,
            json!([{"slot_id": "notes", "text": "draft take"}]),
        );
        let tgt = seed::rec(
            media::TARGET,
            &tid,
            json!({"round_id": round_id, "item_id": iid, "title": iid, "type_revision_id": old_def_id, "context_id": ctx.id(), "publication_ready": true, "candidate_ids": [cid], "metadata": meta}),
        );
        let item = seed::rec(
            media::ITEM,
            &iid,
            json!({"round_id": round_id, "state": "draft", "title": iid, "order": i, "draft_target_id": tid}),
        );
        seed::insert(&mut db, &cand).await;
        seed::insert(&mut db, &tgt).await;
        seed::insert(&mut db, &item).await;
    }
    db.commit().await.unwrap();
}

async fn check_65_hop_and_cycle_parity(m: &MeasuredFixture) {
    seed_hop_fixture(m).await;
    assert_native_hop_parity(m).await;
    assert_browser_hop_rows(m).await;
}

async fn seed_hop_fixture(m: &MeasuredFixture) {
    let mut db = m.f.pool.begin().await.unwrap();
    let (_, def) = seed::seed_type_and_def(
        &mut db,
        PROJECT,
        "type-hop",
        "def-hop",
        "Hop Type",
        seed::default_schema("type-hop"),
    )
    .await;
    seed_display_round(&mut db, "rd-hop", "type-hop", "def-hop", "id-hop").await;
    seed_chain_example(&mut db, &def, "valid65", 65, false).await;
    seed_chain_example(&mut db, &def, "cycle3", 3, true).await;
    db.commit().await.unwrap();
}

async fn assert_native_hop_parity(m: &MeasuredFixture) {
    let mut db = m.f.pool.begin().await.unwrap();
    let display = media::get_record(&mut db, PROJECT, media::ROUND, "rd-hop")
        .await
        .unwrap();
    assert!(
        approved_example(&mut db, &display, "t-valid65", "d-valid65")
            .await
            .unwrap()
            .is_some()
    );
    assert!(!matches!(
        approved_example(&mut db, &display, "t-cycle3", "d-cycle3").await,
        Ok(Some(_))
    ));
    db.commit().await.unwrap();
}

async fn assert_browser_hop_rows(m: &MeasuredFixture) {
    let page = read_real(
        m,
        ReadKind::MediaExamples,
        Some("rd-hop"),
        Some("id-hop"),
        Some("limit=8"),
    )
    .await;
    let ids: Vec<&str> = page["data"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["target_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["t-valid65"]);
}

async fn seed_chain_example(
    db: &mut PgConnection,
    def: &media::Record,
    tag: &str,
    hops: usize,
    make_cycle: bool,
) {
    let (rid, iid, tid, did, cid) = (
        format!("r-{tag}"),
        format!("i-{tag}"),
        format!("t-{tag}"),
        format!("d-{tag}"),
        format!("c-{tag}"),
    );
    let ctx = insert_snapshot_ctx(db, &format!("ctx-{tag}"), &rid, def.id()).await;
    let (owner_r, owner_i) = if make_cycle {
        (format!("pr-{tag}-missing"), format!("pi-{tag}-missing"))
    } else {
        (format!("pr-{tag}-0"), format!("pi-{tag}-0"))
    };
    let oid = seed::seed_object(db, PROJECT, &tid, "hop.png", 1).await;
    let cand = seed::candidate_record(PROJECT, &owner_r, &owner_i, &cid, json!([seed::slot_obj("take", oid, 1)]));
    seed::insert(db, &cand).await;

    let mut prev: Option<(String, String)> = None;
    for step in 0..hops {
        let (pr, pi, pt) = (format!("pr-{tag}-{step}"), format!("pi-{tag}-{step}"), format!("pt-{tag}-{step}"));
        let mut ij = json!({"round_id": pr, "state": "published"});
        if let Some((oi, ot)) = &prev {
            ij["predecessor_item_id"] = json!(oi);
            ij["predecessor_target_id"] = json!(ot);
        } else if make_cycle {
            ij["predecessor_item_id"] = json!(format!("pi-{tag}-{}", hops - 1));
            ij["predecessor_target_id"] = json!(format!("pt-{tag}-{}", hops - 1));
        }
        seed::insert(db, &seed::rec(media::ITEM, &pi, ij)).await;
        seed::insert(db, &seed::rec(media::TARGET, &pt, json!({"round_id": pr, "item_id": pi, "type_revision_id": def.id(), "candidate_ids": [&cid]}))).await;
        prev = Some((pi, pt));
    }
    let (pi, pt) = prev.unwrap();
    let (basis, b64) = seed::basis_pair(tag);
    let tgt = insert_fox_target(db, (&tid, &rid, &iid, tag), (def.id(), ctx.id(), &basis, &b64), slice::from_ref(&cid)).await;
    let item = seed::rec(media::ITEM, &iid, json!({"round_id": rid, "state": "published", "last_decision_id": did, "predecessor_item_id": pi, "predecessor_target_id": pt}));
    seed::insert(db, &item).await;
    let mut round = seed::rec(media::ROUND, &rid, json!({"type_id": "type-hop", "type_revision_id": def.id(), "context_id": ctx.id(), "title": rid, "state": "closed"}));
    let man = seed::seed_inline_manifest(db, &round, def, &ctx, &format!("man-{tag}"), &[(&item, &tgt)]).await;
    round.body["manifest_id"] = json!(man.id());
    seed::insert(db, &round).await;
    let dec = seed::rec("media_owner_decision", &did, json!({"round_id": rid, "item_id": iid, "target_id": tid, "disposition": "accepted", "winner_id": cid, "manifest_id": man.id(), "manifest_digest": man.body["digest"], "review_basis_signature": basis}));
    seed::insert(db, &dec).await;
}

async fn check_examples_edge_windows(m: &MeasuredFixture) {
    seed_window_case(m, "type-p64", "rd-p64", Some(63)).await;
    seed_window_case(m, "type-none", "rd-none", None).await;
    for lim in [4, 2] {
        assert_eq!(drain_examples(m, "rd-p64", lim).await, vec!["wt-type-p64-063"]);
        assert!(drain_examples(m, "rd-none", lim).await.is_empty());
    }
}

async fn seed_window_case(m: &MeasuredFixture, type_id: &str, disp_round: &str, valid_idx: Option<usize>) {
    let mut db = m.f.pool.begin().await.unwrap();
    let (_, def) = seed::seed_type_and_def(&mut db, PROJECT, type_id, &format!("def-{type_id}"), type_id, seed::default_schema(type_id)).await;
    seed_display_round(&mut db, disp_round, type_id, def.id(), &format!("id-{type_id}")).await;
    for i in 0..64 {
        let (rid, iid, tid, did, cid) = (format!("wr-{type_id}-{i:03}"), format!("wi-{type_id}-{i:03}"), format!("wt-{type_id}-{i:03}"), format!("wd-{type_id}-{i:03}"), format!("wc-{type_id}-{i:03}"));
        let ctx = insert_snapshot_ctx(&mut db, &format!("wctx-{type_id}-{i:03}"), &rid, def.id()).await;
        let oid = seed::seed_object(&mut db, PROJECT, &tid, "f.png", 1).await;
        let cand = seed::candidate_record(PROJECT, &rid, &iid, &cid, json!([seed::slot_obj("take", oid, 1)]));
        let (basis, b64) = seed::basis_pair(&format!("{type_id}-{i}"));
        let tgt = insert_fox_target(&mut db, (&tid, &rid, &iid, &tid), (def.id(), ctx.id(), &basis, &b64), slice::from_ref(&cid)).await;
        let item = seed::rec(media::ITEM, &iid, json!({"round_id": rid, "state": "published", "last_decision_id": did}));
        seed::insert(&mut db, &cand).await;
        seed::insert(&mut db, &item).await;
        let mut round = seed::rec(media::ROUND, &rid, json!({"type_id": type_id, "type_revision_id": def.id(), "context_id": ctx.id(), "title": rid, "state": "closed"}));
        let man = seed::seed_inline_manifest(&mut db, &round, &def, &ctx, &format!("wman-{type_id}-{i:03}"), &[(&item, &tgt)]).await;
        round.body["manifest_id"] = json!(man.id());
        seed::insert(&mut db, &round).await;
        let bad_digest = if valid_idx == Some(i) { man.body["digest"].clone() } else { json!(checklist_domain::media_authoring::sha256(b"bad")) };
        let dec = seed::rec("media_owner_decision", &did, json!({"round_id": rid, "item_id": iid, "target_id": tid, "disposition": "accepted", "winner_id": cid, "manifest_id": man.id(), "manifest_digest": bad_digest, "review_basis_signature": basis}));
        seed::insert(&mut db, &dec).await;
    }
    db.commit().await.unwrap();
}

async fn drain_examples(m: &MeasuredFixture, round: &str, lim: usize) -> Vec<String> {
    let item = round.replace("rd-", "id-type-");
    let mut cursor: Option<String> = None;
    let mut out = Vec::new();
    for _ in 0..70 {
        let qs = match &cursor {
            Some(c) => format!("limit={lim}&cursor={c}"),
            None => format!("limit={lim}"),
        };
        let page = read_real(m, ReadKind::MediaExamples, Some(round), Some(&item), Some(&qs)).await;
        for row in page["data"]["rows"].as_array().unwrap() {
            out.push(row["target_id"].as_str().unwrap().to_owned());
        }
        cursor = page["data"]["next_cursor"].as_str().map(str::to_owned);
        if !page["data"]["has_more"].as_bool().unwrap() {
            assert!(cursor.is_none());
            return out;
        }
    }
    panic!("examples window did not terminate");
}
