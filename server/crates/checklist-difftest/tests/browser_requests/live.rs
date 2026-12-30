use super::*;
use checklist_store_events::{EventDraft, finish_transaction};
use net::{Http, body};
use reqwest::{Method, RequestBuilder, StatusCode};
use uuid::Uuid;

const RECEIVERS: &str = "/recipients?answer=a1";
const PARTS: [&str; 3] = ["?more=1", "/answers", RECEIVERS];
const PAINT: &str = "5373bda3-9137-4200-a2f6-bbfaaae44f31";
const REMOVE_PAINT: &str = "UPDATE checklist.objects SET state='trash_pending',trash_key='trash/'||id::text WHERE display_name='paint.png'";

struct Page<'a> {
    http: &'a Http,
    reader: Reader,
    root: String,
}

impl Page<'_> {
    fn get(&self, path: &str) -> RequestBuilder {
        let url = if path.starts_with("/v1/") {
            path.to_owned()
        } else {
            format!("{}{path}", self.root)
        };
        self.http
            .browser_request(&self.http.gateway, Method::GET, &url, &self.reader)
    }
    async fn data(&self, path: &str) -> Value {
        let reply = body(self.get(path)).await;
        assert!(!reply.to_string().contains("hiddenmarker"));
        let address = self.get(path).build().unwrap();
        shared_pages::check(address.url().as_str(), &reply);
        reply["data"].clone()
    }
    async fn tag(&self, path: &str) -> String {
        let response = self.get(path).send().await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
        response.headers()["etag"].to_str().unwrap().to_owned()
    }
    async fn status(&self, path: &str, tag: &str) -> StatusCode {
        self.get(path)
            .header("If-None-Match", tag)
            .send()
            .await
            .unwrap()
            .status()
    }
    async fn cursor(&self) -> String {
        body(self.get("/v1/workspace/bootstrap")).await["event_cursor"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    async fn replay(&self, cursor: &str) -> String {
        let mut response = self
            .get("/v1/events")
            .header("Last-Event-ID", cursor)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let mut out = vec![];
        while !out.windows(13).any(|s| s == b"event: ready\n") {
            out.extend_from_slice(&response.chunk().await.unwrap().unwrap());
        }
        String::from_utf8(out).unwrap()
    }
}

async fn reader_for<'a>(f: &Fixture, http: &'a Http) -> Page<'a> {
    let reader = reader::enroll_all(f).await;
    let p = browser_selector::encode(PROJECT).unwrap();
    Page {
        http,
        reader,
        root: format!("/v1/projects/{p}/requests/r"),
    }
}

async fn change(f: &Fixture, kind: &str, id: &str, sql: &'static str) {
    let mut tx = f.pool.begin().await.unwrap();
    if !sql.is_empty() {
        sqlx::raw_sql(sql).execute(&mut *tx).await.unwrap();
    }
    let draft = if kind == "object" {
        EventDraft::object_removal(PROJECT, id.parse().unwrap())
    } else {
        EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(PROJECT.into()),
            entity_id: Some(id.into()),
            actor: "fixture".into(),
            kind: "updated".into(),
            entity_kind: Some(kind.into()),
            entity_revision: Some(2),
            visibility: if matches!(
                kind,
                "session" | "project" | "status" | "tag" | "task" | "ticket"
            ) {
                "project"
            } else {
                "owner"
            }
            .into(),
            visibility_key: None,
            owner_proof_id: None,
            payload: json!({}),
        }
    };
    finish_transaction(tx, vec![draft], false).await.unwrap();
}

async fn expect_change(
    f: &Fixture,
    p: &Page<'_>,
    kind: &str,
    id: &str,
    sql: &'static str,
    visible: bool,
) {
    let cursor = p.cursor().await;
    change(f, kind, id, sql).await;
    let out = p.replay(&cursor).await;
    let needs_you_frames = out
        .lines()
        .filter(|line| line.starts_with("data:") && line.contains("\"needs_you\""))
        .count();
    assert_eq!(needs_you_frames, usize::from(visible), "{kind} {out}");
    for private in ["notice1", "paint.png", "Painter", "painter"] {
        assert!(!out.contains(private), "{out}");
    }
}

async fn rights(p: &Page<'_>) {
    for path in PARTS {
        let response = p.get(path).send().await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
        let text = response.text().await.unwrap();
        for denied in ["PrincipalMarker", "hiddenmarker", "working_directory"] {
            assert!(!text.contains(denied), "{denied}");
        }
        assert!(
            text.contains("queued") && text.contains("Painter") && text.contains("\"withheld\":[]"),
            "{path}: {text}"
        );
    }
    assert_eq!(
        p.get("/files?kind=submitted")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    for term in ["PrincipalMarker", "hiddenmarker"] {
        let search = p
            .data(&format!("/v1/workspace?surface=requests&text={term}"))
            .await;
        assert_eq!(search["open_count"], "0", "{term}");
    }
}

async fn start_seeded_fixture() -> (MeasuredFixture, Http, net::Running) {
    let m = MeasuredFixture::with_connections(5).await;
    seed(&m, 2).await;
    let (http, run) = Http::start(&m.f).await;
    (m, http, run)
}

#[checklist_test_pg::pg_test]
async fn changes_with_unified_reader() {
    let (m, http, _run) = start_seeded_fixture().await;
    let f = &m.f;
    let p = reader_for(f, &http).await;
    rights(&p).await;
    for state in ["pending", "snoozed", "answered", "cancelled", "canceled"] {
        sqlx::query("UPDATE checklist.human_requests SET state=CASE WHEN $1='snoozed' THEN 'pending' ELSE $1 END,owner_snoozed=($1='snoozed') WHERE id='r'")
            .bind(state).execute(&f.pool).await.unwrap();
        expect_change(f, &p, "message", "notice1", "", true).await;
        expect_change(f, &p, "attachment", "image", "", true).await;
    }
    compat::cancel(f).await;
    canceled(f, &p).await;
    controls(f, &p).await;
}

async fn canceled(f: &Fixture, p: &Page<'_>) {
    let detail = p.data("?more=1").await;
    assert_eq!(detail["item"]["summary"]["status"], "canceled");
    assert_eq!(detail["item"]["actions"], json!([]));
    assert_eq!(p.get("").send().await.unwrap().status(), 404);
    acknowledge_after_cancel(f, p).await;
    absent_from_lists(p).await;
    remove_after_cancel(f, p).await;
    absent_from_lists(p).await;
}

async fn acknowledge_after_cancel(f: &Fixture, p: &Page<'_>) {
    let old = p.get(RECEIVERS).send().await.unwrap();
    expect_change(
        f,
        p,
        "delivery",
        "d",
        "UPDATE checklist.deliveries SET state='acknowledged',acknowledged_at=now() WHERE id='d'",
        true,
    )
    .await;
    for path in PARTS {
        assert!(p.data(path).await.to_string().contains("acknowledged"))
    }
    assert!(old.text().await.unwrap().contains("queued"));
    assert_eq!(p.data(RECEIVERS).await["rows"][0]["state"], "acknowledged");
}

async fn remove_after_cancel(f: &Fixture, p: &Page<'_>) {
    let old = p.get("/answers").send().await.unwrap();
    expect_change(f, p, "object", PAINT, REMOVE_PAINT, true).await;
    assert!(!p.data("/answers").await.to_string().contains("paint.png"));
    assert!(old.text().await.unwrap().contains("paint.png"));
    assert!(!p.data("?more=1").await.to_string().contains("paint.png"));
}

async fn absent_from_lists(p: &Page<'_>) {
    for query in ["", "&text=ochre"] {
        let list = p
            .data(&format!(
                "/v1/workspace?surface=requests&owner_inbox_status=all{query}"
            ))
            .await;
        assert_eq!(list["rows"], json!([]));
        for k in ["open_count", "answered_count", "snoozed_count"] {
            assert_eq!(list[k], "0")
        }
    }
}

async fn controls(f: &Fixture, p: &Page<'_>) {
    sqlx::raw_sql("INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,created_at)
       VALUES ('project-identity','other',1,'ticket-cache-1','system','system','service','note','holder','private',now());
       INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,recipient_generation,state,created_at,external_outcome)
       VALUES ('project-identity','another',1,'other','painter',1,'queued',now(),'never_dispatched')").execute(&f.pool).await.unwrap();
    expect_change(f, p, "message", "other", "", false).await;
    expect_change(f, p, "delivery", "another", "", false).await;
    expect_change(f, p, "attachment", "unrelated", "", false).await;
    expect_change(
        f,
        p,
        "delivery",
        "d",
        "UPDATE checklist.human_requests SET state='superseded' WHERE id='r'",
        false,
    )
    .await;
    expect_change(f, p, "attachment", "image", "", false).await;
    for path in PARTS {
        assert_eq!(p.get(path).send().await.unwrap().status(), 404)
    }
    revoked(f, p).await;
}

async fn revoked(f: &Fixture, p: &Page<'_>) {
    sqlx::query("UPDATE checklist.human_requests SET state='canceled' WHERE id='r'")
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.projects
         (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,
          settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,
          next_triage_number)
         VALUES ('other-active',1,'Other Active','OA','allowed',1,1,1,1,30,1,1,1)
         ON CONFLICT (id) DO UPDATE SET archived=false",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let before = p.cursor().await;
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
    let invalidated = p
        .get("/v1/events")
        .header("Last-Event-ID", before)
        .send()
        .await
        .unwrap();
    assert_eq!(invalidated.status(), 409);
    expect_change(f, p, "attachment", "image", "", false).await;
    expect_change(
        f,
        p,
        "object",
        "5373bda3-9137-4200-a2f6-bbfaaae44f31",
        "",
        false,
    )
    .await;
    expect_change(f, p, "delivery", "d", "", false).await;
    f.service
        .revoke_browser_reader(&f.operator, p.reader.revoke())
        .await
        .unwrap();
    for path in PARTS {
        assert_eq!(p.get(path).send().await.unwrap().status(), 401);
    }
}

#[checklist_test_pg::pg_test]
async fn request_file_changes_refresh_visible_detail_without_replacing_the_summary() {
    let m = MeasuredFixture::with_connections(5).await;
    seed(&m, 2).await;
    let (http, _run) = Http::start(&m.f).await;
    let page = reader_for(&m.f, &http).await;
    let list = "/v1/workspace?surface=requests";
    let list_tag = page.tag(list).await;
    assert_eq!(page.data(list).await["open_count"], "1");
    let cursor = page.cursor().await;
    change(&m.f, "attachment", "unrelated", "").await;
    assert!(!page.replay(&cursor).await.contains("\"needs_you\""));
    assert_eq!(page.status(list, &list_tag).await, 304);

    let answers = page.tag("/answers").await;
    let files = page.tag("/files?kind=submitted").await;
    assert_eq!(page.status("/answers", &answers).await, 304);
    assert_eq!(page.status("/files?kind=submitted", &files).await, 304);
    for path in ["?more=1", "/answers"] {
        assert!(
            page.data(path).await.to_string().contains("paint.png"),
            "{path}"
        );
    }
    let cursor = page.cursor().await;
    change(&m.f, "object", PAINT, REMOVE_PAINT).await;
    assert!(page.replay(&cursor).await.contains("\"needs_you\""));
    assert_eq!(page.status(list, &list_tag).await, 304);
    assert_eq!(page.status("/answers", &answers).await, 200);
    assert_eq!(page.status("/files?kind=submitted", &files).await, 200);
    for path in ["?more=1", "/answers"] {
        assert!(
            !page.data(path).await.to_string().contains("paint.png"),
            "{path}"
        );
    }
}

#[checklist_test_pg::pg_test]
async fn names_revalidate_only_when_read() {
    let m = MeasuredFixture::with_connections(5).await;
    seed(&m, 2).await;
    let (http, _run) = Http::start(&m.f).await;
    let page = reader_for(&m.f, &http).await;
    let paths = [
        "/v1/workspace?surface=requests",
        "/v1/workspace?surface=requests&text=Painter",
        "/answers",
        RECEIVERS,
    ];
    let mut tags = vec![];
    for path in paths {
        let tag = page.tag(path).await;
        assert_eq!(page.status(path, &tag).await, 304);
        tags.push(tag);
    }
    let cursor = page.cursor().await;
    change(&m.f,"session","painter","UPDATE checklist.sessions SET revision=revision+1,details='{\"label\":\"Illustrator\"}' WHERE id='painter'").await;
    assert!(page.replay(&cursor).await.contains("agents"));
    for ((path, tag), expected) in paths.iter().zip(&tags).zip([304, 200, 200, 200]) {
        assert_eq!(page.status(path, tag).await, expected, "{path}");
    }
    assert_eq!(page.data(paths[1]).await["open_count"], "0");
    assert_eq!(
        page.data("/v1/workspace?surface=requests&text=Illustrator")
            .await["open_count"],
        "1"
    );
    for path in PARTS {
        assert!(page.data(path).await.to_string().contains("Illustrator"))
    }
    for (kind, id) in [
        ("attachment", "image"),
        ("object", "5373bda3-9137-4200-a2f6-bbfaaae44f31"),
    ] {
        let tag = page.tag("/answers").await;
        change(&m.f, kind, id, "").await;
        assert_eq!(page.status("/answers", &tag).await, 200);
    }
}

#[path = "compat.rs"]
mod compat;
