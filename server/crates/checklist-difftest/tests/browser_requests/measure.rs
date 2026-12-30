use super::*;
use ReadKind::*;
use checklist_domain::identity::BrowserCapability;
use checklist_store_owner_service::owner_inbox::DRAFT_READINESS;
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{
        BrowserBody, BrowserReadSpec,
        browser_protocol::{ReadKind, ReadPath, ReadQuery},
    },
};
use std::time::Instant;

async fn read(m: &MeasuredFixture, kind: ReadKind, raw: &str) -> Value {
    let selector = browser_selector::encode(PROJECT).unwrap();
    let query = ReadQuery::parse(kind, (!raw.is_empty()).then_some(raw)).unwrap();
    let spec = BrowserReadSpec {
        path: ReadPath {
            kind,
            project: Some(&selector),
            object: (kind != NeedsYou).then_some("r"),
            item: None,
        },
        query: &query,
        capability: BrowserCapability::NeedsYouRead,
        validator: None,
        draft_readiness: DRAFT_READINESS,
    };
    m.proxy.counts.reset();
    let response =
        m.f.service
            .project_access()
            .owner_web_rich(&m.f.owner.access_token, &CursorKey::new(1, [77; 32]), spec)
            .await
            .unwrap_or_else(|err| panic!("{kind:?}: {err:?}"));
    let BrowserBody::Json(body) = response.body else {
        panic!("json expected")
    };
    let statements = m.proxy.counts.executed();
    let grant = statements
        .iter()
        .position(|s| s.contains("SELECT g.project_id::text,g.generation::bigint,p.revision"))
        .unwrap();
    let count = statements[grant..]
        .iter()
        .filter(|s| !s.starts_with("COMMIT"))
        .count();
    let cap = match kind {
        Request => 9,
        RequestAnswers => 7,
        NeedsYou => 3,
        _ => 4,
    };
    assert!(count <= cap, "{kind:?}: {count} > {cap}");
    assert!(!body.to_string().contains("hiddenmarker"));
    body["data"].clone()
}

#[checklist_test_pg::pg_test]
async fn page_to_the_end() {
    let m = MeasuredFixture::new().await;
    let _ = (
        &m.machine_issuer,
        &m.agent,
        &m.browser_issuer,
        m.browser_request(),
        m.proxy.counts.snapshot(),
        m.proxy.counts.round_trips(),
    );
    seed(&m, 62).await;
    sqlx::raw_sql(include_str!("heavy.sql"))
        .execute(&m.f.pool)
        .await
        .unwrap();
    let detail = read(&m, Request, "more=1").await;
    assert_eq!(detail["item"]["answer_total"], "62");
    assert_eq!(detail["item"]["answers"].as_array().unwrap().len(), 50);
    assert_eq!(detail["item"]["forms"].as_array().unwrap().len(), 1);
    assert_eq!(detail["item"]["answers"][0]["recipient_total"], "5000");
    assert_eq!(
        detail["item"]["answers"][0]["recipients"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    for kind in ["submitted", "earlier_request", "earlier_review"] {
        assert_eq!(detail["item"]["file_totals"][kind], "300");
        traverse(&m, RequestFiles, &format!("kind={kind}"), 300).await;
    }
    traverse(&m, RequestAnswers, "limit=10", 62).await;
    traverse(&m, RequestRecipients, "answer=a1", 5000).await;
    for term in [
        "Painter",
        "ochre",
        "rainbow",
        "vermilion",
        "sienna",
        "shade",
        "CA-1",
    ] {
        assert_eq!(search(&m, term).await, "1", "{term}");
    }
    for term in [
        "hiddenmarker",
        "PrincipalMarker",
        "working_directory",
        "a61",
    ] {
        assert_eq!(search(&m, term).await, "0", "{term}")
    }
    sqlx::raw_sql(include_str!("forty.sql"))
        .execute(&m.f.pool)
        .await
        .unwrap();
    byte_cuts(&m).await;
    timings(&m).await;
}

async fn search(m: &MeasuredFixture, term: &str) -> Value {
    read(m, NeedsYou, &format!("surface=requests&text={term}")).await["open_count"].clone()
}

async fn traverse(m: &MeasuredFixture, k: ReadKind, raw: &str, total: usize) {
    let mut query = raw.to_owned();
    let mut count = 0;
    loop {
        let page = read(m, k, &query).await;
        let rows = page["rows"].as_array().unwrap();
        for row in rows {
            count += 1;
            match k {
                RequestAnswers => assert_eq!(row["id"], format!("a{count}")),
                RequestRecipients => assert_eq!(row["place"], count.to_string()),
                RequestFiles => assert!(row["attachment_id"].is_string()),
                _ => unreachable!(),
            }
        }
        if page["has_more"] != true {
            check_original_labels(k, rows, &page);
            break;
        }
        assert!(!rows.is_empty() && count < total);
        query = format!("{raw}&cursor={}", page["next_cursor"].as_str().unwrap());
    }
    assert_eq!(count, total)
}

async fn timings(m: &MeasuredFixture) {
    for (kind, q) in [
        (Request, "more=1"),
        (RequestAnswers, "limit=50"),
        (RequestFiles, "kind=earlier_review"),
        (RequestFiles, "kind=earlier_request"),
        (RequestRecipients, "answer=a1"),
        (NeedsYou, "surface=requests&text=rainbow"),
    ] {
        let mut times = vec![];
        for _ in 0..20 {
            let start = Instant::now();
            read(m, kind, q).await;
            times.push(start.elapsed());
        }
        times.sort();
        eprintln!(
            "{kind:?} {q} p95 {:?}, {} total wire statements including transaction and authentication",
            times[18],
            m.proxy.counts.statements()
        );
        if !cfg!(debug_assertions) {
            assert!(times[18].as_millis() < 250)
        }
    }
}

#[checklist_test_pg::pg_test]
async fn empty_request() {
    let m = MeasuredFixture::new().await;
    seed(&m, 0).await;
    assert_eq!(
        read(&m, Request, "more=1").await["item"]["answer_total"],
        "0"
    );
    assert_eq!(read(&m, RequestAnswers, "").await["rows"], json!([]));
    assert_eq!(
        read(&m, RequestFiles, "kind=submitted").await["rows"],
        json!([])
    );
}

#[checklist_test_pg::pg_test]
async fn counts_match_the_two_native_surfaces() {
    let m = MeasuredFixture::new().await;
    let f = &m.f;
    sqlx::raw_sql("INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,
        requester_label,form_revision,blocking,state,owner_snoozed,created_at,form,details)
        SELECT 'project-identity',kind||'-'||name,1,
          CASE WHEN kind<>'notice' THEN 'ticket-cache-1' END,'system','Gouache',1,false,
          CASE WHEN name='snoozed' THEN 'pending' ELSE name END,name='snoozed',now(),
          '{\"title\":\"Mix\"}',jsonb_build_object('kind',kind)
        FROM unnest(ARRAY['notice','question','backup','configuration','owner_admission','recovery']) kind
        CROSS JOIN unnest(ARRAY['pending','open','answered','resolved','snoozed','superseded','canceled','cancelled']) name")
        .execute(&f.pool).await.unwrap();
    assert_eq!(search(&m, "Gouache").await, "2");
    for expected in [12, 0] {
        let data = read(&m, NeedsYou, "surface=requests").await;
        assert_eq!(data["open_count"], expected.to_string());
        check_native_counts(f, expected).await;
        sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
            .bind(PROJECT)
            .execute(&f.pool)
            .await
            .unwrap();
    }
}

#[checklist_test_pg::pg_test]
async fn dock_and_your_tickets_cover_each_assignment_spelling() {
    use checklist_store_projects::Read;
    let m = MeasuredFixture::new().await;
    let f = &m.f;
    for (owner, details) in [
        (true, json!({})),
        (false, json!({"planned_assignee":"human"})),
        (false, json!({"planned_assignee":{"kind":"human"}})),
        (false, json!({"assignee":"human"})),
    ] {
        sqlx::query("UPDATE checklist.tickets SET assigned_owner=$1,details=$2,revision=revision+1 WHERE id='ticket-cache-1'")
            .bind(owner).bind(details).execute(&f.pool).await.unwrap();
        let args = json!({"view":{"surface":"tickets","status_filter":"all","tag_filter":"all",
            "planned_assignee":"human","group_by":"status","order_by":"manual"}});
        let result = f
            .service
            .read_project_resource_conditional(
                &f.owner.access_token,
                Read::Tickets(Some(PROJECT)),
                &args,
                None,
            )
            .await
            .unwrap();
        let page = &result.data["tickets_page"];
        assert_eq!(page["human_task_count"], 1);
        assert_eq!(page["matched_count"], page["human_task_count"]);
    }
}

#[checklist_test_pg::pg_test]
async fn small_request_with_result_explanation_and_custom_text() {
    let m = MeasuredFixture::new().await;
    seed(&m, 2).await;
    sqlx::query(
        "UPDATE checklist.request_responses SET payload=jsonb_set(payload,'{answers}',$1)
        WHERE id='a1'",
    )
    .bind(json!([
        {"question_id":"q","custom_text":"Payne grey"},
        {"question_id":"t1","result":"approved"},
        {"question_id":"t2","result":"passed"}
    ]))
    .execute(&m.f.pool)
    .await
    .unwrap();
    let detail = read(&m, Request, "more=1").await;
    let page = read(&m, RequestAnswers, "").await;
    let answer = &detail["item"]["answers"][0];
    assert_eq!(answer, &page["rows"][0]);
    assert_eq!(answer["values"][0]["custom_text"], "Payne grey");
    assert_eq!(answer["values"][1]["result"], "approved");
    assert_eq!(answer["values"][2]["result"], "passed");
    assert_eq!(answer["explanation"], "ochre");
    assert_eq!(answer["complete"], false);
    assert_eq!(search(&m, "Payne").await, "1");
    assert_eq!(
        read(&m, RequestRecipients, "answer=a1").await["rows"][0]["name"],
        "Painter"
    );
    assert_eq!(
        read(&m, RequestFiles, "kind=earlier_review").await["rows"],
        json!([])
    );
}

fn check_original_labels(k: ReadKind, rows: &[Value], page: &Value) {
    if k == RequestAnswers {
        assert_eq!(rows[0]["form"], "kept");
        assert_eq!(rows[1]["form"], "not_kept");
        assert_eq!(
            page["forms"][0]["fields"][0]["options"][0]["label"],
            "Burnt sienna"
        );
    }
}

async fn check_native_counts(f: &Fixture, expected: i32) {
    use checklist_store_owner_service::owner_inbox::{WorkspaceCursorKey, WorkspaceQuery};
    use checklist_store_runtime::owner_inbox::workspace;
    for (query, path) in [
        (
            json!({"surface":"requests","owner_inbox_status":"open"}),
            "/owner_inbox/actionable_count",
        ),
        (json!({"surface":"requests"}), "/needs_you_count"),
    ] {
        let query: WorkspaceQuery = serde_json::from_value(query).unwrap();
        let page = workspace(
            &f.store,
            f.service.clone(),
            &f.owner.access_token,
            &query,
            &WorkspaceCursorKey::new(1, &[1; 32]),
        )
        .await
        .unwrap();
        assert_eq!(page.pointer(path).unwrap(), expected);
    }
}

async fn byte_cuts(m: &MeasuredFixture) {
    let detail = read(m, Request, "more=1").await;
    let item = &detail["item"];
    assert_eq!(item["answer_total"], "62");
    let answers = item["answers"].as_array().unwrap();
    check_cut(answers, &item["forms"], 1 << 20);
    check_sequence(answers, &item["forms"], 0);
    assert_eq!(answers[0]["recipient_total"], "5000");
    let mut query = "limit=50".to_owned();
    let mut seen = 0;
    loop {
        let page = read(m, RequestAnswers, &query).await;
        let rows = page["rows"].as_array().unwrap();
        if page["has_more"] == true {
            check_cut(rows, &page["forms"], 2 << 20);
        }
        check_sequence(rows, &page["forms"], seen);
        seen += rows.len();
        if page["has_more"] != true {
            break;
        }
        query = format!("limit=50&cursor={}", page["next_cursor"].as_str().unwrap());
    }
    assert_eq!(seen, 62);
    for kind in ["earlier_request", "submitted", "earlier_review"] {
        let files = read(m, RequestFiles, &format!("kind={kind}")).await;
        let date = files["rows"][0]["recorded_at"].as_str().unwrap();
        assert!(date.contains('T') && date.contains(':'), "{kind}: {date}");
        if kind == "earlier_request" {
            assert!(date.starts_with("2023-11-14T22:18:20"), "{date}");
        }
    }
}

fn check_cut(answers: &[Value], forms: &Value, budget: usize) {
    let bytes = json!({"answers":answers,"forms":forms}).to_string().len();
    eprintln!(
        "history budget {budget}, {} rows, {bytes} bytes",
        answers.len()
    );
    assert!((budget - 110_000..=budget).contains(&bytes));
    assert!(!answers.is_empty() && answers.len() < 50);
}

fn check_sequence(rows: &[Value], forms: &Value, start: usize) {
    for (index, row) in rows.iter().enumerate() {
        let n = index + start;
        assert_eq!(row["id"], format!("a{}", n + 1));
        if n < 50 {
            check_revision(row, forms, 2 + n % 40);
        }
    }
}

fn check_revision(row: &Value, forms: &Value, revision: usize) {
    assert_eq!(row["form"], "kept");
    assert_eq!(row["complete"], false);
    assert_eq!(row["form_revision"], revision.to_string());
    let form = forms
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["revision"] == row["form_revision"])
        .unwrap();
    let question = &form["fields"][0];
    assert_eq!(question["label"], format!("Form {revision}"));
    let options = question["options"].as_array().unwrap();
    let choices = row["values"][0]["choice_ids"].as_array().unwrap();
    assert_eq!(choices.len(), 100);
    assert_eq!(options.len(), 100);
    for (i, option) in options.iter().enumerate() {
        assert_eq!(option["id"], choices[i]);
        let label = option["label"].as_str().unwrap();
        assert_eq!(label.len(), 1000);
        assert!(label.starts_with(&format!("{revision}-{i}-")));
    }
}
