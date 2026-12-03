use super::{
    FIXTURE,
    commands::{capture, confirm, publication},
    harness::{Harness, User},
};
use crate::identity_fixture::{OTHER_PROJECT, PROJECT, command_digest};
use checklist_domain::media_authoring::sha256;
use checklist_store::media_authoring::Method as Authoring;
use checklist_store::media_intake::Method::*;
use serde_json::{Map, Value, json};

async fn mixed_draft_page(h: &Harness, args: Value) -> Value {
    if std::env::var("CHECKLIST_CAPTURE_MIXED_DRAFT").as_deref() != Ok("1") {
        return h.preview_args(User::Owner, &args).await.unwrap();
    }

    // Use the same owner preview request, retaining the HTTP body before decoding it.
    let mut body = args;
    body["project_id"] = json!(PROJECT);
    let response = h
        .client
        .post(format!("{}/v1/commands/media_publication_preview", h.base))
        .bearer_auth(&h.fixture.owner.access_token)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let bytes = response.bytes().await.unwrap();
    println!("MIXED_DRAFT_PAGE {}", std::str::from_utf8(&bytes).unwrap());
    let envelope: Value = serde_json::from_slice(&bytes).unwrap();
    envelope["data"].clone()
}

pub async fn mixed_draft() {
    let h = Harness::new(|_| None).await;
    let owner = User::Owner;
    let round = h.create_round("Mixed Draft").await;
    let round_id = round["id"].as_str().unwrap();
    let b = add_unselected_item(&h, round_id).await;
    let seed = b"checklist.media.publication.selection.v1";
    let unready = h.preview(owner, round_id).await.unwrap();
    assert_eq!(unready["items"][0]["publication_ready"], false);
    assert_eq!(unready["selection"]["item_count"], 0);
    assert_eq!(unready["selection"]["digest"], sha256(seed));
    assert!(
        unready["selection"]["window"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    let a = create_item(
        &h,
        &json!({"round_id":round_id,"title":"A",
        "candidates":[{"slots":[{"slot_id":"text","text":"Ready inline A"}]}]}),
    )
    .await;
    let mut pages = Vec::new();
    let first = mixed_draft_page(&h, json!({"round_id":round_id,"limit":1})).await;
    assert_eq!(first["has_more"], true);
    assert!(first["selection"].is_null());
    let last = mixed_draft_page(
        &h,
        json!({"round_id":round_id,"limit":1,"cursor":first["next_cursor"]}),
    )
    .await;
    assert_eq!(last["has_more"], false);
    assert!(last["next_cursor"].is_null());
    assert!(
        last["round"] == first["round"],
        "preview round header changed across pages"
    );
    assert_eq!(last["round"]["state"], "draft");
    assert_eq!(last["round"]["id"], round_id);
    assert_eq!(last["round"]["project_id"], PROJECT);
    for page in [&first, &last] {
        let [row] = page["items"].as_array().unwrap().as_slice() else {
            panic!("expected one preview row per page");
        };
        pages.push(row);
    }
    assert!(pages[0]["item_id"].as_str().unwrap() < pages[1]["item_id"].as_str().unwrap());
    let ready: Vec<_> = pages
        .iter()
        .filter(|row| row["publication_ready"] == true)
        .collect();
    assert_eq!(ready.len(), 1);
    let row = ready[0];
    assert_eq!(row["item_id"], a["id"]);
    assert_eq!(row["expected_revision"], a["revision"]);
    assert_eq!(row["target_id"], a["draft_target"]["id"]);
    assert_eq!(
        row["review_basis_signature"],
        a["draft_target"]["review_basis_signature"]
    );
    assert!(
        pages
            .iter()
            .any(|row| row["publication_ready"] == false && row["item_id"] == b["id"])
    );

    let terminal = &last["selection"];
    assert_eq!(terminal["item_count"].as_u64(), Some(ready.len() as u64));
    let mut frame = ring::digest::digest(&ring::digest::SHA256, seed)
        .as_ref()
        .to_vec();
    for value in [
        row["item_id"].as_str().unwrap(),
        &row["expected_revision"].to_string(),
        row["target_id"].as_str().unwrap(),
        row["review_basis_signature"].as_str().unwrap(),
    ] {
        checklist_domain::media_authoring::atom(&mut frame, value);
    }
    assert_eq!(terminal["digest"], sha256(&frame));
    assert!(terminal["window"].as_str().is_some_and(|s| !s.is_empty()));

    let published = h
        .command(
            owner,
            Publish,
            &json!({"round_id":round_id,
        "expected_revision":last["round"]["revision"],
        "observed_context_token":last["round"]["observed_context_token"],"selection":terminal}),
        )
        .await
        .unwrap();
    assert_eq!(published["state"], "open");
    assert_eq!(published["manifest"]["item_count"], 1);
    for (item, is_published) in [(&a, true), (&b, false)] {
        let read = h
            .read_authoring(
                owner,
                Authoring::ItemGet,
                &json!({"round_id":round_id,"item_id":item["id"]}),
            )
            .await;
        assert_eq!(read["published"], is_published);
        assert_eq!(
            read["revision"].as_i64().unwrap(),
            item["revision"].as_i64().unwrap() + i64::from(is_published)
        );
    }
}

pub async fn frozen() {
    let h = Harness::new(|_| None).await;
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let mut trace = Map::new();
    let owner = User::Owner;
    let worker = User::Worker;
    let round = h.create_round("Frozen intake").await;
    let round_id = round["id"].as_str().unwrap();
    let initial = h
        .command(
            worker,
            Preview,
            &json!({"round_id":round_id,"text":fixture["text"]}),
        )
        .await
        .unwrap();
    let intake = initial["id"].as_str().unwrap();
    assert_eq!(initial["rows"][0]["sha256"], fixture["sha256_first"]);
    assert_eq!(initial["rows"][1]["source_index"], 1);
    assert_eq!(initial["rows"][3]["source_index"], 4);
    trace.insert(
        "duplicate_status".into(),
        initial["rows"][2]["status"].clone(),
    );
    assert_eq!(
        h.get(User::Peer, PROJECT, &json!({"intake_id":intake}))
            .await
            .unwrap_err(),
        "FORBIDDEN"
    );
    assert!(
        h.get(owner, OTHER_PROJECT, &json!({"intake_id":intake}))
            .await
            .is_err()
    );

    let first = initial["rows"][0]["id"].clone();
    let second = initial["rows"][1]["id"].clone();
    let duplicate = initial["rows"][2]["id"].clone();
    let fourth = initial["rows"][3]["id"].clone();
    let premature = capture(&initial, json!([first]));
    trace.insert(
        "capture_before_confirm".into(),
        json!(h.command(worker, Capture, &premature).await.unwrap_err()),
    );
    // Older persisted heads can use the immutable plan envelope without the compact header.
    sqlx::query("UPDATE checklist.media_records SET details=details-'plan_info' WHERE id=$1 AND family='media_intake'")
        .bind(intake).execute(&h.fixture.pool).await.unwrap();
    let moved = h
        .get(worker, PROJECT, &json!({"intake_id":intake}))
        .await
        .unwrap();
    assert_eq!(moved["plan"], initial["plan"]);
    let revised = h
        .command(
            worker,
            Revise,
            &json!({"intake_id":intake,"expected_revision":initial["revision"],
        "resolutions":[{"row_id":duplicate,"disposition":"skip"}]}),
        )
        .await
        .unwrap();
    assert_ne!(initial["plan_id"], revised["plan_id"]);
    assert_ne!(initial["plan"]["digest"], revised["plan"]["digest"]);
    assert_eq!(initial["row_ids"], revised["row_ids"]);
    assert_eq!(
        h.command(
            worker,
            Confirm,
            &json!({"intake_id":intake,"expected_revision":revised["revision"],
        "plan_id":initial["plan_id"],"plan_digest":initial["plan"]["digest"]})
        )
        .await
        .unwrap_err(),
        "MEDIA_PLAN_REQUIRED"
    );
    let confirmed = h
        .command(worker, Confirm, &confirm(&revised))
        .await
        .unwrap();
    trace.insert(
        "capture_duplicates".into(),
        json!(
            h.command(worker, Capture, &capture(&confirmed, json!([first, first])))
                .await
                .unwrap_err()
        ),
    );
    let partial = h
        .command(worker, Capture, &capture(&confirmed, json!([first])))
        .await
        .unwrap();
    trace.insert("partial".into(), partial["state"].clone());

    let preview = h.preview(owner, round_id).await.unwrap();
    let only_captured = publication(&preview);
    trace.insert(
        "publish_incomplete".into(),
        json!(h.command(owner, Publish, &only_captured).await.unwrap_err()),
    );
    let captured = h
        .command(worker, Capture, &capture(&partial, json!([fourth, second])))
        .await
        .unwrap();
    trace.insert("ready".into(), captured["state"].clone());
    assert_eq!(
        captured["committed_row_ids"],
        json!([first, second, fourth])
    );
    assert_eq!(captured["skipped_row_ids"], json!([duplicate]));
    assert_eq!(
        captured["rows"][0]["mapping_revision"],
        revised["rows"][0]["mapping_revision"]
    );

    let old_plan: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.media_records WHERE id=$1 AND family='media_intake_plan'",
    )
    .bind(initial["plan_id"].as_str().unwrap())
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(old_plan["rows"][2]["disposition"], "unresolved");
    let immutable = sqlx::query("UPDATE checklist.media_records SET details='{}' WHERE id=$1")
        .bind(initial["plan_id"].as_str().unwrap())
        .execute(&h.fixture.pool)
        .await;
    assert!(immutable.is_err());
    let preview = h.preview(owner, round_id).await.unwrap();
    sqlx::query(r#"UPDATE checklist.projects SET details=details||'{"brief":"Synthetic project context"}'::jsonb WHERE id=$1"#)
        .bind(PROJECT).execute(&h.fixture.pool).await.unwrap();
    assert_eq!(
        h.command(owner, Publish, &publication(&preview))
            .await
            .unwrap_err(),
        "MEDIA_PROJECT_CONTEXT_REQUIRED"
    );
    sqlx::query("UPDATE checklist.projects SET details=details-'brief' WHERE id=$1")
        .bind(PROJECT)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let mut bad = publication(&preview);
    bad["items"][0]["review_basis_signature"] = json!("0".repeat(64));
    trace.insert(
        "stale_basis".into(),
        json!(h.command(owner, Publish, &bad).await.unwrap_err()),
    );
    assert_eq!(
        h.preview(owner, round_id).await.unwrap()["round"]["state"],
        "draft"
    );

    let publish = publication(&preview);
    let signed = h.sign(owner, Publish, &publish).await;
    let queued = h.send(owner, Publish, &publish, &signed).await.unwrap();
    assert_eq!(queued["command_outcome"], "accepted");
    let pending = h.start(owner, Publish, &queued).await;
    h.finish(Publish, pending).await.unwrap();
    let recovered = h.send(owner, Publish, &publish, &signed).await.unwrap();
    assert_eq!(queued["operation_id"], recovered["operation_id"]);
    let replayed = h.send(owner, Publish, &publish, &signed).await.unwrap();
    assert_eq!(recovered, replayed);
    let round = &replayed["data"];
    trace.insert("published".into(), round["state"].clone());
    let manifest: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.media_records WHERE id=$1 AND family='media_round_manifest'",
    )
    .bind(round["manifest_id"].as_str().unwrap())
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    trace.insert(
        "published_items".into(),
        json!(manifest["items"].as_array().unwrap().len()),
    );
    assert_eq!(manifest["items"].as_array().unwrap().len(), 3);
    let manifests: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.media_records WHERE family='media_round_manifest' AND round_id=$1")
        .bind(round_id).fetch_one(&h.fixture.pool).await.unwrap();
    assert_eq!(manifests, 1);

    let tsv_round = h.create_round("Literal TSV").await;
    let tsv_round = tsv_round["id"].as_str().unwrap();
    let tsv_input = json!({"round_id":tsv_round,"tsv":fixture["tsv"],"mapping":{"input":"tsv","assignments":[
        {"field_id":"votes","source":{"kind":"column","column_id":"votes"}}]}});
    let tsv = h.command(worker, Preview, &tsv_input).await.unwrap();
    assert_eq!(tsv["rows"][0]["metadata"]["votes"], 2.5);
    assert_eq!(tsv["rows"][0]["title"], "Literal");
    let tsv = h.command(worker, Confirm, &confirm(&tsv)).await.unwrap();
    let tsv = h
        .command(worker, Capture, &capture(&tsv, tsv["row_ids"].clone()))
        .await
        .unwrap();
    assert_eq!(tsv["state"], "captured");
    let view = h.preview(owner, tsv_round).await.unwrap();
    let mut worker_args = publication(&view);
    let worker_view = h.worker_round(worker, tsv_round).await;
    worker_args["observed_context_token"] = worker_view["observed_context_token"].clone();
    trace.insert(
        "owner_only_worker".into(),
        json!(h.command(worker, Publish, &worker_args).await.unwrap_err()),
    );
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
        .bind(PROJECT)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let worker_result = h.command(worker, Publish, &worker_args).await.unwrap();
    trace.insert("allowed_worker".into(), worker_result["state"].clone());

    for (key, value) in &trace {
        assert_eq!(*value, fixture["trace"][key], "{key}");
    }
    assert_eq!(trace.len(), 11);
    println!(
        "3Gb frozen trace SHA-256 {}",
        checklist_domain::media_authoring::sha256(&serde_json::to_vec(&trace).unwrap())
    );
}

pub async fn limits() {
    let h = Harness::new(|_| None).await;
    let round = h.create_round("Bounded intake").await;
    let source = (0..202)
        .map(|index| format!("Line {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let preview = h
        .command(
            User::Worker,
            Preview,
            &json!({"round_id":round["id"],"text":source}),
        )
        .await
        .unwrap();
    let id = &preview["id"];
    assert_eq!(preview["rows"].as_array().unwrap().len(), 50);
    assert_eq!(preview["row_count"], 202);
    let page1 = h
        .get(User::Worker, PROJECT, &json!({"intake_id":id,"limit":200}))
        .await
        .unwrap();
    assert_eq!(page1["rows"].as_array().unwrap().len(), 200);
    let cursor = &page1["next_cursor"];
    let tail = h
        .get(
            User::Worker,
            PROJECT,
            &json!({"intake_id":id,"limit":200,"cursor":cursor}),
        )
        .await
        .unwrap();
    assert_eq!(tail["rows"].as_array().unwrap().len(), 2);
    assert_eq!(tail["rows"][0]["source_index"], 200);
    assert_eq!(tail["has_more"], false);
    assert_eq!(
        h.get(
            User::Owner,
            PROJECT,
            &json!({"intake_id":id,"limit":200,"cursor":cursor})
        )
        .await
        .unwrap_err(),
        "CURSOR_RESET"
    );
    assert_eq!(
        h.get(User::Worker, PROJECT, &json!({"intake_id":id,"limit":201}))
            .await
            .unwrap_err(),
        "INVALID_INPUT"
    );
    let confirmed = h
        .command(User::Worker, Confirm, &confirm(&preview))
        .await
        .unwrap();
    assert_eq!(
        h.get(
            User::Worker,
            PROJECT,
            &json!({"intake_id":id,"limit":200,"cursor":cursor})
        )
        .await
        .unwrap_err(),
        "CURSOR_RESET"
    );
    let more = [
        page1["row_ids"].as_array().unwrap().as_slice(),
        &tail["row_ids"].as_array().unwrap()[..1],
    ]
    .concat();
    assert_eq!(
        h.command(User::Worker, Capture, &capture(&confirmed, json!(more)))
            .await
            .unwrap_err(),
        "INVALID_INPUT"
    );
    let result = h
        .command(
            User::Worker,
            Capture,
            &capture(&confirmed, page1["row_ids"].clone()),
        )
        .await
        .unwrap();
    assert_eq!(result["state"], "partial");
    let result = h
        .command(
            User::Worker,
            Capture,
            &capture(&result, tail["row_ids"].clone()),
        )
        .await
        .unwrap();
    assert_eq!(result["state"], "captured");
}

pub async fn large_round(count: usize, paged: bool) {
    let h = Harness::new(|_| None).await;
    let owner = User::Owner;
    let round = h.create_round("Publish more than 2,048 items").await;
    let round_id = round["id"].as_str().unwrap();
    for start in (0..count).step_by(200) {
        let text = (start..(start + 200).min(count))
            .map(|index| format!("Captured line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let intake = h
            .command(
                User::Worker,
                Preview,
                &json!({"round_id":round_id,"text":text}),
            )
            .await
            .unwrap();
        let head = h
            .get(
                User::Worker,
                PROJECT,
                &json!({"intake_id":intake["id"],"limit":200}),
            )
            .await
            .unwrap();
        let confirmed = h
            .command(User::Worker, Confirm, &confirm(&intake))
            .await
            .unwrap();
        let captured = h
            .command(
                User::Worker,
                Capture,
                &capture(&confirmed, head["row_ids"].clone()),
            )
            .await
            .unwrap();
        assert_eq!(captured["state"], "captured");
    }

    let unselected = if paged {
        Some(add_unselected_item(&h, round_id).await)
    } else {
        None
    };
    let mut query = json!({"round_id":round_id,"limit":200});
    let mut observed = std::collections::BTreeSet::new();
    let mut staged = Value::Null;
    let last = loop {
        let page = h.preview_args(owner, &query).await.unwrap();
        let items = page["items"].as_array().unwrap();
        assert!(items.len() <= 200);
        let header = &page["round"];
        assert_eq!(header["revision"], round["revision"]);
        let mut chosen = Vec::new();
        for item in items {
            if !paged {
                assert_eq!(item["publication_ready"], true);
            }
            if item["publication_ready"] == true {
                assert!(observed.insert(item["item_id"].as_str().unwrap().to_owned()));
                chosen.push(json!({"item_id":item["item_id"],"target_id":item["target_id"],
                    "expected_revision":item["expected_revision"],"review_basis_signature":item["review_basis_signature"]}));
            }
        }
        if paged && !chosen.is_empty() {
            let mut stage = json!({"round_id":round_id,"selection_items":chosen});
            if !staged.is_null() {
                stage["selection_cursor"] = staged;
            }
            staged = h.preview_args(owner, &stage).await.unwrap()["selection"]["staged"].clone();
            assert!(staged.is_string());
        }
        if page["has_more"] == false {
            break page;
        }
        assert!(page["selection"].is_null());
        if !paged && query.get("cursor").is_none() {
            add_unselected_item(&h, round_id).await;
        }
        query["cursor"] = page["next_cursor"].clone();
    };
    assert_eq!(observed.len(), count);
    assert_eq!(last["selection"]["item_count"], count);
    let selection = if paged {
        json!({"staged":staged})
    } else {
        last["selection"].clone()
    };
    let mut publish = json!({"round_id":round_id,"expected_revision":last["round"]["revision"],
        "observed_context_token":last["round"]["observed_context_token"],"selection":selection});
    assert!(publish.to_string().len() < 512);

    if !paged {
        // A bad final digest fails after visiting the pages. The transaction restores
        // earlier Draft heads and leaves no manifest or provisional targets.
        let good_digest = publish["selection"]["digest"].clone();
        publish["selection"]["digest"] = json!("0".repeat(64));
        assert_eq!(
            h.command(owner, Publish, &publish).await.unwrap_err(),
            "MEDIA_BASIS_CHANGED"
        );
        let retained: (i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE family='media_round_manifest'),
                    count(*) FILTER (WHERE family='media_item_target' AND details ? 'published_from_target_id')
             FROM checklist.media_records WHERE round_id=$1",
        ).bind(round_id).fetch_one(&h.fixture.pool).await.unwrap();
        assert_eq!(retained, (0, 0));
        publish["selection"]["digest"] = good_digest;
    }
    let signed = h.sign(owner, Publish, &publish).await;
    let accepted = h.send(owner, Publish, &publish, &signed).await.unwrap();
    assert_eq!(accepted["command_outcome"], "accepted");
    let running = if paged {
        let pinned: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.query_snapshots
            WHERE NOT isfinite(expires_at)",
        )
        .fetch_one(&h.fixture.pool)
        .await
        .unwrap();
        assert_eq!(pinned as usize, count.div_ceil(200));
        h.fixture.store.restart_operations().await.unwrap();
        let retained: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.query_snapshots
             WHERE isfinite(expires_at) AND expires_at > clock_timestamp() + interval '29 days'",
        )
        .fetch_one(&h.fixture.pool)
        .await
        .unwrap();
        assert_eq!(retained, pinned);
        let envelope = h
            .fixture
            .service
            .owner_challenge(
                &h.fixture.owner.access_token,
                Publish.name(),
                Some(PROJECT),
                accepted["command_id"].as_str().unwrap().parse().unwrap(),
                command_digest(Publish.name(), Some(PROJECT), &publish),
            )
            .await
            .unwrap()
            .envelope;
        let fresh = checklist_store::identity::OwnerHeaders {
            device_id: h.fixture.owner.issuer_id.clone(),
            challenge_id: envelope.challenge_id,
            signature: h.fixture.owner_key.sign(&envelope),
        };
        let resumed = h
            .send_with_owner_headers(owner, Publish, &publish, &signed, Some(&fresh))
            .await
            .unwrap();
        assert_eq!(resumed["command_outcome"], "accepted");
        assert_eq!(resumed["operation_id"], accepted["operation_id"]);
        resumed
    } else {
        accepted.clone()
    };
    let pending = h.start(owner, Publish, &running).await;
    h.finish(Publish, pending).await.unwrap();
    let recovered = h.send(owner, Publish, &publish, &signed).await.unwrap();
    assert_eq!(recovered["operation_id"], accepted["operation_id"]);
    assert_eq!(recovered["data"]["state"], "open");
    assert_eq!(recovered["data"]["manifest"]["item_count"], count);
    if paged {
        let extended: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.query_snapshots WHERE expires_at > clock_timestamp()+interval '1 day'",
        ).fetch_one(&h.fixture.pool).await.unwrap();
        assert_eq!(extended, 0);
    }
    let mut db = h.fixture.pool.acquire().await.unwrap();
    let manifest = checklist_store::media_authoring::get_record(
        &mut db,
        PROJECT,
        "media_round_manifest",
        recovered["data"]["manifest_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    let mut stored = std::collections::BTreeSet::new();
    let mut first_member = None;
    let mut ordinal = 0;
    while let Some(members) =
        checklist_store::media_intake::manifest_member_page(&mut db, &manifest, ordinal)
            .await
            .unwrap()
    {
        assert!((1..=32).contains(&members.len()));
        for item in members {
            assert!(stored.insert(item["item_id"].as_str().unwrap().to_owned()));
            if first_member.is_none() {
                first_member = Some(item);
            }
        }
        ordinal += 1;
    }
    assert_eq!(
        manifest.body["page_count"].as_u64(),
        paged.then_some(ordinal)
    );
    assert_eq!(stored, observed);
    drop(db);
    if let Some(unselected) = unselected {
        assert_paged_authoring_reads(&h, round_id, &manifest, &first_member.unwrap(), &unselected)
            .await;
    }
    let open = h
        .preview_args(owner, &json!({"round_id":round_id,"limit":1}))
        .await
        .unwrap();
    assert_eq!(open["round"]["state"], "open");
    assert_eq!(open["items"].as_array().unwrap().len(), 1);
    assert!(open["round"].get("manifest").is_none());
}

async fn assert_paged_authoring_reads(
    h: &Harness,
    round: &str,
    manifest: &checklist_store::media_authoring::Record,
    member: &Value,
    draft: &Value,
) {
    use checklist_store::media_authoring::Method::{ItemGet, ItemPage, RoundGet, RoundHeader};
    let query = json!({"round_id":round});
    let header = h.read_authoring(User::Owner, RoundHeader, &query).await;
    assert_eq!(header["manifest"]["id"], manifest.id());
    assert_eq!(header["manifest"]["digest"], manifest.body["digest"]);
    assert_eq!(header["manifest"]["item_count"], 4097);
    assert_eq!(header["manifest"]["page_count"], 129);
    assert!(header["manifest"].get("items").is_none());

    let worker = h.read_authoring(User::Worker, RoundGet, &query).await;
    assert_eq!(worker["manifest"]["digest"], manifest.body["digest"]);
    assert_eq!(worker["total"], 4098);
    assert_eq!(worker["has_more"], true);
    let next = h
        .read_authoring(
            User::Worker,
            RoundGet,
            &json!({"round_id":round,"cursor":worker["next_cursor"]}),
        )
        .await;
    assert_ne!(next["items"][0]["item_id"], worker["items"][0]["item_id"]);
    let owner_page = h.read_authoring(User::Owner, ItemPage, &query).await;
    assert_eq!(owner_page["total"], 4098);
    assert_eq!(owner_page["has_more"], true);

    let target = |item: &Value| json!({"round_id":round,"item_id":item["item_id"]});
    let selected = h
        .read_authoring(User::Owner, ItemGet, &target(member))
        .await;
    assert_eq!(selected["published"], true);
    assert_eq!(selected["target"]["id"], member["target_id"]);
    assert_eq!(selected["target"]["revision"], member["target_revision"]);
    assert_eq!(
        selected["target"]["review_basis_signature"],
        member["review_basis_signature"]
    );
    let unselected = h
        .read_authoring(
            User::Owner,
            ItemGet,
            &json!({"round_id":round,"item_id":draft["id"]}),
        )
        .await;
    assert_eq!(unselected["published"], false);
    assert_eq!(unselected["target"]["id"], draft["draft_target_id"]);

    let rows = worker["items"].as_array().unwrap();
    let selected = rows
        .iter()
        .find(|row| row["item_id"] == member["item_id"])
        .unwrap();
    assert_eq!(selected["target_id"], member["target_id"]);
    let sorted =
        json!({"round_id":round,"limit":1,"list":{"sort":[{"key":"title","order":"ascending"}]}});
    let sorted_owner = h.read_authoring(User::Owner, ItemPage, &sorted).await;
    assert_eq!(sorted_owner["rows"][0]["id"], draft["id"]);
    assert_eq!(
        sorted_owner["rows"][0]["target_id"],
        draft["draft_target_id"]
    );

    for row in rows {
        if row["item_id"] == draft["id"] {
            assert_eq!(row["target_id"], draft["draft_target_id"]);
            return;
        }
    }
    let mut page = next;
    for _ in 1..4098_usize.div_ceil(100) {
        if let Some(row) = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["item_id"] == draft["id"])
        {
            assert_eq!(row["target_id"], draft["draft_target_id"]);
            return;
        }
        assert_eq!(
            page["has_more"], true,
            "unselected Draft missing from worker round"
        );
        page = h
            .read_authoring(
                User::Worker,
                RoundGet,
                &json!({"round_id":round,"cursor":page["next_cursor"]}),
            )
            .await;
    }
    panic!("unselected Draft missing from worker round");
}

async fn add_unselected_item(h: &Harness, round_id: &str) -> Value {
    create_item(
        h,
        &json!({"round_id":round_id,"title":"An unrelated Draft"}),
    )
    .await
}

async fn create_item(h: &Harness, args: &Value) -> Value {
    let method = Authoring::ItemCreate;
    let signed =
        crate::identity_fixture::sign_command(&h.fixture, method.name(), Some(PROJECT), args).await;
    let receipt = h
        .fixture
        .service
        .write_media(
            &h.fixture.owner.access_token,
            method,
            PROJECT,
            args,
            signed.mutation(),
        )
        .await
        .unwrap_or_else(|fault| panic!("{fault:?}"));
    use checklist_store::admission::{ReceiptBody, ReceiptOutcome, Terminal};
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))) = receipt.outcome
    else {
        panic!("Draft item creation failed")
    };
    data
}

pub async fn intake_etag() {
    let h = Harness::new(|_| None).await;
    let worker = User::Worker;
    let round = h.create_round("Use a scoped HTTP intake validator").await;
    let text = (0..51)
        .map(|index| format!("ETag line {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let intake = h
        .command(
            worker,
            Preview,
            &json!({"round_id":round["id"],"text":text}),
        )
        .await
        .unwrap();
    let query = json!({"intake_id":intake["id"],"limit":200});
    let full = h.get_response(worker, PROJECT, &query, None).await;
    assert_eq!(full.status(), reqwest::StatusCode::OK);
    let tag = full.headers()["etag"].to_str().unwrap().to_owned();
    let body: Value = serde_json::from_slice(&full.bytes().await.unwrap()).unwrap();
    assert_eq!(body["data"]["rows"].as_array().unwrap().len(), 51);
    let conditional = h.get_response(worker, PROJECT, &query, Some(&tag)).await;
    assert_eq!(conditional.status(), reqwest::StatusCode::NOT_MODIFIED);
    let other_issuer = h
        .get_response(User::Owner, PROJECT, &query, Some(&tag))
        .await;
    assert_eq!(other_issuer.status(), reqwest::StatusCode::OK);
    assert_ne!(other_issuer.headers()["etag"], tag);
    let partial = h
        .get_response(
            worker,
            PROJECT,
            &json!({"intake_id":intake["id"]}),
            Some(&tag),
        )
        .await;
    assert_eq!(partial.status(), reqwest::StatusCode::OK);
    assert!(partial.headers().get("etag").is_none());

    let mut command = confirm(&intake);
    command["if_match"] = json!(tag);
    let confirmed = h.command(worker, Confirm, &command).await.unwrap();
    assert_eq!(confirmed["state"], "capturing");
    assert_eq!(
        h.command(worker, Confirm, &command).await.unwrap_err(),
        "REVISION_CONFLICT"
    );
    let updated = h.get_response(worker, PROJECT, &query, Some(&tag)).await;
    assert_eq!(updated.status(), reqwest::StatusCode::OK);
    assert_ne!(updated.headers()["etag"].to_str().unwrap(), tag);
    let wildcard = h.get_response(worker, PROJECT, &query, Some("*")).await;
    assert_eq!(wildcard.status(), reqwest::StatusCode::OK);
    assert_eq!(wildcard.headers()["etag"], updated.headers()["etag"]);
    let mut stale_basis = confirm(&confirmed);
    stale_basis["if_match"] = json!(format!(
        "\"{}-{}",
        confirmed["revision"],
        tag.split_once('-').unwrap().1
    ));
    assert_eq!(
        h.command(worker, Confirm, &stale_basis).await.unwrap_err(),
        "REVISION_CONFLICT"
    );
}

pub async fn publication_and_revision() {
    let h = Harness::new(|_| None).await;
    for publish_first in [false, true] {
        let round = h
            .create_round("Publish and revise the skipped duplicate")
            .await;
        let round_id = round["id"].as_str().unwrap();
        let worker = User::Worker;
        let owner = User::Owner;
        let intake = h
            .command(
                worker,
                Preview,
                &json!({"round_id":round_id,"text":"Keep\nKeep"}),
            )
            .await
            .unwrap();
        let skipped = intake["rows"][1]["id"].clone();
        let intake = h.command(worker, Revise, &json!({"intake_id":intake["id"],
            "expected_revision":intake["revision"],"resolutions":[{"row_id":skipped,"disposition":"skip"}]}))
            .await.unwrap();
        let confirmed = h.command(worker, Confirm, &confirm(&intake)).await.unwrap();
        let captured = h
            .command(
                worker,
                Capture,
                &capture(&confirmed, json!([confirmed["rows"][0]["id"]])),
            )
            .await
            .unwrap();
        let preview = h.preview(owner, round_id).await.unwrap();
        let publish = publication(&preview);
        let signed = h.sign(owner, Publish, &publish).await;
        let accepted = h.send(owner, Publish, &publish, &signed).await.unwrap();
        let pending = h.start(owner, Publish, &accepted).await;
        let revise = json!({"intake_id":captured["id"],"expected_revision":captured["revision"],
            "resolutions":[{"row_id":skipped,"disposition":"skip","title":"Reviewed skip"}]});
        let revised = if publish_first {
            h.finish(Publish, pending).await.unwrap();
            h.command(worker, Revise, &revise).await
        } else {
            let revised = h.command(worker, Revise, &revise).await;
            h.finish(Publish, pending).await.unwrap();
            revised
        };
        let result = h.send(owner, Publish, &publish, &signed).await;
        let head = h
            .get(worker, PROJECT, &json!({"intake_id":captured["id"]}))
            .await
            .unwrap();
        let manifests: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.media_records WHERE round_id=$1 AND family='media_round_manifest'",
        ).bind(round_id).fetch_one(&h.fixture.pool).await.unwrap();
        if publish_first {
            assert_eq!(revised.unwrap_err(), "MEDIA_ROUND_NOT_DRAFT");
            assert_eq!(result.unwrap()["data"]["state"], "open");
            assert_eq!(head["plan_id"], captured["plan_id"]);
            assert_eq!(manifests, 1);
        } else {
            assert_eq!(head["plan_id"], revised.unwrap()["plan_id"]);
            assert_ne!(head["plan_id"], captured["plan_id"]);
            assert_eq!(result.unwrap_err(), "MEDIA_PLAN_REQUIRED");
            assert_eq!(manifests, 0);
        }
    }
}
