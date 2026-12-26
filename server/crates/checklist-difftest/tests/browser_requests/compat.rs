use super::*;

#[path = "regressions.rs"]
mod regressions;

async fn review_fixture() -> MeasuredFixture {
    let m = MeasuredFixture::with_connections(5).await;
    seed(&m, 2).await;
    let f = &m.f;
    let evidence = json!({"kind":"artifact","artifact_refs":[{"artifact_id":"image","sha256":"ab".repeat(32)}],"acceptance_evidence":[]});
    let mut db = f.pool.begin().await.unwrap();
    sqlx::raw_sql(include_str!("review.sql"))
        .execute(&mut *db)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.manifests SET digest=$1,details=$2 WHERE id='manifest'")
        .bind(Digest::canonical(&evidence).unwrap().as_bytes())
        .bind(json!({"evidence":evidence}))
        .execute(&mut *db)
        .await
        .unwrap();
    checklist_store_core::lock_project_work(&mut db, PROJECT)
        .await
        .unwrap();
    checklist_store_runtime::review::bind_human_gate(&mut db, PROJECT, "r", "review_request")
        .await
        .unwrap();
    db.commit().await.unwrap();
    m
}

async fn unavailable(p: &Page<'_>, label: &str) {
    let old = p.get("").send().await.unwrap();
    assert_eq!(old.status(), 404, "{label}");
    let detail = p.data("?more=1").await;
    let item = &detail["item"];
    assert_eq!(item["protected"], true, "{label}");
    assert_eq!(item["target"], Value::Null, "{label}");
    assert_eq!(item["actions"], json!([]), "{label}");
    assert_eq!(p.get("/answers").send().await.unwrap().status(), 200);
}

#[tokio::test]
async fn legacy_and_protected_detail() {
    let m = MeasuredFixture::with_connections(5).await;
    seed(&m, 2).await;
    let f = &m.f;
    let (http, _run) = Http::start(f).await;
    let p = reader_for(f, &http, false).await;
    let original = p.data("").await;
    let fields = original["item"]["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 30);
    assert_eq!(fields[0].as_object().unwrap().len(), 7);
    assert_eq!(original["item"].as_object().unwrap().len(), 5);
    assert!(original["item"]["summary"].get("purpose").is_none());
    assert_eq!(original["item"]["answers"][0].as_object().unwrap().len(), 5);
    let apply = |sql: &'static str| async move {
        sqlx::raw_sql(sql).execute(&f.pool).await.unwrap();
    };
    apply("UPDATE checklist.human_requests SET target_attachment_id='image',target_digest=decode(repeat('ab',32),'hex') WHERE id='r'").await;
    let good = p.data("").await;
    assert_eq!(good["item"]["target"]["sha256"], "ab".repeat(32));
    assert_eq!(p.data("?more=1").await["item"]["files"][0]["kept"], true);
    apply("UPDATE checklist.attachments SET sha256=decode(repeat('cd',32),'hex') WHERE id='image'")
        .await;
    unavailable(&p, "replaced").await;
    apply("UPDATE checklist.attachments SET sha256=decode(repeat('ab',32),'hex'),unlinked=true WHERE id='image'").await;
    unavailable(&p, "unlinked").await;
    apply(
        "UPDATE checklist.attachments SET unlinked=false WHERE id='image';
           UPDATE checklist.objects SET state='missing' WHERE display_name='paint.png'",
    )
    .await;
    unavailable(&p, "missing").await;
    apply(
        r#"UPDATE checklist.human_requests SET target_attachment_id=NULL,target_digest=NULL,
          details=details||'{"review_request_id":"review_request"}' WHERE id='r'"#,
    )
    .await;
    unavailable(&p, "review only").await;
    apply(
        "UPDATE checklist.human_requests SET details=details-'review_request_id',
           form=form||'{\"target_attachment_id\":\"image\"}'::jsonb WHERE id='r'",
    )
    .await;
    unavailable(&p, "embedded only").await;
}

#[tokio::test]
async fn recipient_and_file_cursors_bind_all_selectors() {
    let m = MeasuredFixture::with_connections(5).await;
    seed(&m, 62).await;
    let f = &m.f;
    sqlx::raw_sql(include_str!("heavy.sql"))
        .execute(&f.pool)
        .await
        .unwrap();
    let (http, _run) = Http::start(f).await;
    let p = reader_for(f, &http, false).await;
    for (path, wrong) in [
        (RECEIVERS, "/recipients?answer=a2"),
        ("/files?kind=submitted", "/files?kind=earlier_review"),
    ] {
        reject_replay(&p, path, wrong).await;
    }
}

async fn reject_replay(p: &Page<'_>, path: &str, wrong: &str) {
    let mut next = path.to_owned();
    for _ in 0..2 {
        let data = p.data(&next).await;
        check_envelope(path, &data);
        let cursor = data["next_cursor"].as_str().unwrap();
        let reply = p
            .get(&format!("{wrong}&cursor={cursor}"))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 409);
        assert!(reply.text().await.unwrap().contains("CURSOR_RESET"));
        next = format!("{path}&cursor={cursor}");
    }
}

fn check_envelope(path: &str, data: &Value) {
    if path == RECEIVERS {
        assert_eq!(data["request_id"], "r");
        assert_eq!(data["parent_id"], "r");
        assert_eq!(data["answer_id"], "a1");
        assert_eq!(data["withheld"], json!([]));
    }
}

#[tokio::test]
async fn all_shared_change_classes() {
    let m = review_fixture().await;
    let f = &m.f;
    let (http, _run) = Http::start(f).await;
    let p = reader_for(f, &http, false).await;
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../../apps/macos/Tests/Shared/live-classes.json"
    ))
    .unwrap();
    for row in fixture["cases"].as_array().unwrap() {
        let kind = row["kind"].as_str().unwrap();
        let id = match kind {
            "request" | "human_request" => "r",
            "task" | "ticket" => "ticket-cache-1",
            "message" => "notice1",
            "delivery" => "d",
            "attachment" => "image",
            "object" => "5373bda3-9137-4200-a2f6-bbfaaae44f31",
            "session" => "painter",
            "project" => PROJECT,
            _ => kind,
        };
        let cursor = p.cursor().await;
        change(f, kind, id, "").await;
        let out = p.replay(&cursor).await;
        assert!(
            row["classes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|class| out.contains(&class.to_string())),
            "{row} {out}"
        );
    }
}

pub(super) async fn cancel(f: &Fixture) {
    use checklist_store_admission::{ReceiptOutcome, RemovalScope, Terminal};
    use checklist_store_runtime::identity::OwnerCommand;
    sqlx::query(
        "UPDATE checklist.human_requests SET state='pending',owner_snoozed=false WHERE id='r'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let args = json!({"request_id":"r","expected_revision":1,"form_revision":301,"reason":"Finished elsewhere"});
    let method = "human_request_cancel";
    let signed = fixtures::sign_command(f, method, Some(PROJECT), &args).await;
    let mutation = signed.mutation();
    let receipt = f
        .service
        .submit_owner_communication(
            &f.owner.access_token,
            OwnerCommand {
                method,
                project: Some(PROJECT),
                command_id: mutation.command_id,
                admission: mutation.admission,
                signature: mutation.signature,
                args: &args,
                legacy_digest: None,
                removal_scope: RemovalScope::Project,
                removes_content: false,
            },
            f.store.clone(),
            None,
        )
        .await
        .unwrap();
    assert!(
        matches!(
            receipt.outcome,
            ReceiptOutcome::Terminal(Terminal::Success(_))
        ),
        "{:?}",
        receipt.outcome
    );
}
