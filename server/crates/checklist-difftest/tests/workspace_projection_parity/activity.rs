use super::*;

#[checklist_test_pg::pg_test]
async fn owner_overview_work_groups_distinguish_progress_waits_and_fenced_handlers() {
    let (fixture, read, server) = open_seeded(include_str!("work_health.sql")).await;
    let selected = data(
        read.fetch([("surface", "overview"), ("project_id", PROJECT)])
            .await,
    )
    .await;
    let groups = &selected["groups"];
    assert_eq!(groups["needs_active"]["total"], 4);
    let active = groups["needs_active"]["rows"].as_array().unwrap();
    let owner = active.iter().find(|row| row["id"] == "owner-work").unwrap();
    assert_eq!(owner["active_work"]["session_state"], "owner");
    assert_eq!(groups["needs_quiet"]["total"], 1);
    assert_eq!(groups["needs_quiet"]["rows"][0]["id"], "stale");
    assert_eq!(groups["needs_recovery"]["total"], 3);
    let recovered = groups["needs_recovery"]["rows"].as_array().unwrap();
    for (ticket, state) in [("ended", "ended"), ("fenced", "unknown")] {
        let row = recovered.iter().find(|row| row["id"] == ticket).unwrap();
        assert_eq!(row["active_work"]["session_state"], state);
    }
    check_work_group_fences(&fixture, &read).await;
    server.abort();
}

async fn check_work_group_fences(fixture: &Fixture, read: &Reader) {
    let query = [("surface", "needs_active"), ("limit", "1")];
    let page = data(read.fetch(query).await).await;
    assert_eq!(page["total"], 5);
    let cursor = ("cursor", page["next_cursor"].as_str().unwrap());
    let foreign = read
        .fetch([query[0], query[1], cursor, ("project_id", OTHER_PROJECT)])
        .await;
    assert_eq!(foreign.status(), StatusCode::CONFLICT);
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=statement_timestamp() WHERE project_id=$1 AND issuer_id='health-worker'")
        .bind(PROJECT).execute(&fixture.pool).await.unwrap();
    assert_eq!(
        read.fetch([query[0], query[1], cursor]).await.status(),
        StatusCode::CONFLICT
    );
}

#[checklist_test_pg::pg_test]
async fn owner_activity_pages_matching_events_with_scope_and_window_fences() {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    add_events(
        &fixture,
        [
            ("task_completed", PROJECT, "First match", "project"),
            ("work_checkpoint", PROJECT, "Unrelated", "project"),
            ("review_recorded", PROJECT, "Second match", "owner"),
            ("task_created", PROJECT, "Invisible match", "operator"),
            ("task_completed", OTHER_PROJECT, "Archived match", "project"),
        ],
    )
    .await;
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
        .bind(OTHER_PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let (read, server) = open_reader(&fixture).await;
    let first = read.page(None, "MATCH", None).await;
    assert_eq!(first["total"], 2);
    assert_eq!(first["rows"][0]["kind"], "review_recorded");
    assert_eq!(first["rows"][0]["project_id"], PROJECT);
    assert!(first["rows"][0].get("seq").is_none());
    assert!(first["rows"][0]["data"].get("private_field").is_none());
    let next = first["next_cursor"].as_str().unwrap();
    add_events(
        &fixture,
        [("task_created", PROJECT, "Newest match", "project")],
    )
    .await;
    check_pages(&read, next).await;
    check_authority(&fixture, &read, next).await;
    server.abort();
}

async fn seed_historical_monthly_events(pool: &sqlx::PgPool) {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS checklist.events_2025_10 PARTITION OF checklist.events \
             FOR VALUES FROM ('2025-10-01 00:00:00+00') TO ('2025-11-01 00:00:00+00');
         CREATE TABLE IF NOT EXISTS checklist.events_2025_11 PARTITION OF checklist.events \
             FOR VALUES FROM ('2025-11-01 00:00:00+00') TO ('2025-12-01 00:00:00+00');
         CREATE TABLE IF NOT EXISTS checklist.events_2025_12 PARTITION OF checklist.events \
             FOR VALUES FROM ('2025-12-01 00:00:00+00') TO ('2026-01-01 00:00:00+00');",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "WITH rows(seq, occurred_at, reason) AS (VALUES
             (501::bigint, '2025-10-15T10:00:00Z'::timestamptz, 'M10-a'),
             (502::bigint, '2025-10-20T10:00:00Z'::timestamptz, 'M10-b'),
             (503::bigint, '2025-11-15T10:00:00Z'::timestamptz, 'M11-a'),
             (504::bigint, '2025-12-10T10:00:00Z'::timestamptz, 'M12-a'),
             (505::bigint, '2025-12-20T10:00:00Z'::timestamptz, 'M12-b')
         ), ids AS (
             INSERT INTO checklist.event_ids(id, seq, occurred_at)
             SELECT gen_random_uuid()::text, seq, occurred_at FROM rows
             RETURNING id, seq, occurred_at
         )
         INSERT INTO checklist.events(seq, occurred_at, id, project_id, entity_id, actor, kind, \
             entity_kind, entity_revision, visibility, payload)
         SELECT ids.seq, ids.occurred_at, ids.id, $1, $1, 'fixture-owner', 'task_completed', \
             'project', 1, 'project', jsonb_build_object('reason', rows.reason)
         FROM ids JOIN rows ON rows.seq = ids.seq",
    )
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.installation SET event_head = GREATEST(event_head, 505)")
        .execute(pool)
        .await
        .unwrap();
}

async fn fetch_activity_page(read: &Reader, cursor: Option<&str>) -> Value {
    let mut url = read.url.clone();
    url.query_pairs_mut().extend_pairs([("surface", "activity"), ("limit", "2")]);
    if let Some(c) = cursor {
        url.query_pairs_mut().append_pair("cursor", c);
    }
    let resp = read.client.get(url).bearer_auth(&read.bearer).send().await.unwrap();
    data(resp).await
}

fn append_page_reasons(page: &Value, seen: &mut Vec<String>) {
    assert_eq!(page["total"], 5);
    let rows = page["rows"].as_array().unwrap();
    seen.extend(rows.iter().map(|r| r["data"]["reason"].as_str().unwrap().to_owned()));
}

async fn walk_activity_pages(read: &Reader) -> Vec<String> {
    let (mut cursor, mut seen) = (None::<String>, Vec::new());
    for _ in 0..10 {
        let page = fetch_activity_page(read, cursor.as_deref()).await;
        append_page_reasons(&page, &mut seen);
        let Some(next) = page["next_cursor"].as_str() else {
            break;
        };
        cursor = Some(next.to_owned());
    }
    seen
}

#[checklist_test_pg::pg_test]
async fn owner_activity_walks_multiple_monthly_partitions_newest_first() {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    seed_historical_monthly_events(&fixture.pool).await;
    let (read, server) = open_reader(&fixture).await;
    let seen = walk_activity_pages(&read).await;
    assert_eq!(seen, vec!["M12-b", "M12-a", "M11-a", "M10-b", "M10-a"]);
    server.abort();
}

async fn check_pages(read: &Reader, next: &str) {
    let second = read.page(None, "MATCH", Some(next)).await;
    assert_eq!(second["total"], 2);
    assert_eq!(second["rows"][0]["data"]["reason"], "First match");
    assert_eq!(second["has_more"], false);
    let back = second["previous_cursor"].as_str().unwrap();
    let first_again = read.page(None, "MATCH", Some(back)).await;
    assert_eq!(first_again["rows"][0]["data"]["reason"], "Second match");
    assert_eq!(read.page(None, "MATCH", None).await["total"], 3);
    let archived = read.page(Some(OTHER_PROJECT), "MATCH", None).await;
    assert_eq!(archived["rows"][0]["data"]["reason"], "Archived match");
    let mismatch = read
        .request(None, "Unrelated", Some(next))
        .send()
        .await
        .unwrap();
    assert_eq!(mismatch.status(), StatusCode::CONFLICT);
}

async fn check_authority(fixture: &Fixture, read: &Reader, next: &str) {
    let machine = read.machine_reader(fixture).await;
    let reply = machine.request(None, "MATCH", None).send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    revoke_other_owner(fixture).await;
    let reply = read
        .request(Some(OTHER_PROJECT), "MATCH", None)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    let reply = read
        .request(None, "MATCH", Some(next))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::CONFLICT);
    let mut url = read.url.clone();
    url.query_pairs_mut()
        .extend_pairs([("surface", "requests"), ("project_id", PROJECT)]);
    let response = read
        .client
        .get(url)
        .bearer_auth(&read.bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

pub(super) struct Reader {
    pub(super) client: Client,
    pub(super) url: Url,
    pub(super) bearer: String,
}

pub(super) async fn open_seeded(sql: &'static str) -> (Fixture, Reader, tokio::task::JoinHandle<()>) {
    let fixture = Fixture::new().await;
    sqlx::raw_sql(sql).execute(&fixture.pool).await.unwrap();
    let (read, server) = open_reader(&fixture).await;
    (fixture, read, server)
}

pub(super) async fn open_reader(fixture: &Fixture) -> (Reader, tokio::task::JoinHandle<()>) {
    let (client, url, server) = serve(fixture).await;
    let read = Reader {
        client,
        url,
        bearer: fixture.owner.access_token.clone(),
    };
    (read, server)
}

pub(super) async fn revoke_other_owner(fixture: &Fixture) {
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(OTHER_PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
}

impl Reader {
    pub(super) async fn machine_reader(&self, fixture: &Fixture) -> Self {
        let (_, machine) = fixture.machine(Permission::Read).await;
        Self {
            client: self.client.clone(),
            url: self.url.clone(),
            bearer: machine.access_token,
        }
    }
    pub(super) async fn fetch<const N: usize>(&self, query: [(&str, &str); N]) -> reqwest::Response {
        let mut url = self.url.clone();
        url.query_pairs_mut().extend_pairs(query);
        self.client
            .get(url)
            .bearer_auth(&self.bearer)
            .send()
            .await
            .unwrap()
    }

    fn request(
        &self,
        project: Option<&str>,
        text: &str,
        cursor: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let mut url = self.url.clone();
        url.query_pairs_mut().extend_pairs([
            ("surface", "activity"),
            ("text", text),
            ("limit", "1"),
        ]);
        if let Some(project) = project {
            url.query_pairs_mut().append_pair("project_id", project);
        }
        if let Some(cursor) = cursor {
            url.query_pairs_mut().append_pair("cursor", cursor);
        }
        self.client.get(url).bearer_auth(&self.bearer)
    }

    async fn page(&self, project: Option<&str>, text: &str, cursor: Option<&str>) -> Value {
        let reply = self.request(project, text, cursor).send().await.unwrap();
        data(reply).await
    }
}

pub(super) async fn data(reply: reqwest::Response) -> Value {
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(reply.headers()["cache-control"], "no-store");
    let body: Value = serde_json::from_str(&reply.text().await.unwrap()).unwrap();
    body["data"].clone()
}

async fn add_events<const N: usize>(fixture: &Fixture, rows: [(&str, &str, &str, &str); N]) {
    let events = rows
        .into_iter()
        .map(|(kind, project, reason, visibility)| EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(project.to_owned()),
            entity_id: Some(project.to_owned()),
            actor: "fixture-owner".to_owned(),
            kind: kind.to_owned(),
            entity_kind: Some("project".to_owned()),
            entity_revision: Some(1),
            visibility: visibility.to_owned(),
            visibility_key: None,
            owner_proof_id: None,
            payload: json!({"reason":reason,"private_field":"fixture internal value"}),
        })
        .collect();
    finish_transaction(fixture.pool.begin().await.unwrap(), events, false)
        .await
        .unwrap();
}

pub(super) async fn serve(fixture: &Fixture) -> (Client, Url, tokio::task::JoinHandle<()>) {
    let router = owner_inbox::router(
        fixture.store.clone(),
        fixture.service.clone(),
        WorkspaceCursorKey::new(1, &[41; 32]),
        |_, value| Json(value.clone()).into_response(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/v1/workspace", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = Client::builder().no_proxy().build().unwrap();
    (client, url, server)
}
