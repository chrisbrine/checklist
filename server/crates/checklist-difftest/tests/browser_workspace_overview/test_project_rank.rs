use crate::fixtures::{Fixture, OTHER_PROJECT, OWNER_ID, PROJECT};
use crate::helpers::{
    browser_get, get_error, get_no_store_data, owner_web_get, revoke_project_grant,
};
use crate::net::{Http, Running, body};
use crate::reader::{Reader, enroll_all};
use crate::seed::{insert_open_ticket, seed_projects_bulk};
use checklist_api_identity::owner_workspace;
use reqwest::{RequestBuilder, StatusCode};
use serde_json::{Value, json};

type Count = (String, u64);

async fn seed(fixture: &Fixture, count: usize) -> (Reader, Vec<Count>) {
    let expected: Vec<Count> = (1..=count)
        .map(|n| (format!("p{n:02}"), u64::from(n == 1)))
        .collect();
    // Reverse storage order so it cannot accidentally satisfy the numeric name sort.
    let ids: Vec<_> = expected.iter().rev().map(|(id, _)| id.clone()).collect();
    let names: Vec<_> = (1..=count).rev().map(|n| format!("Folder {n}")).collect();
    seed_projects_bulk(fixture, &ids, &names).await;
    insert_open_ticket(fixture, "p01", "busy", "SC-1", "queued", "Open").await;
    let reader = enroll_all(fixture).await;
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id IN ($1, $2)")
        .bind(PROJECT)
        .bind(OTHER_PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
    (reader, expected)
}

#[derive(Clone, Copy, Debug)]
enum Route {
    Native,
    OwnerWeb,
    Browser,
}

struct Reads {
    http: Http,
    fixture: Fixture,
    reader: Reader,
    _run: Running,
}

impl Reads {
    async fn start(count: usize) -> (Self, Vec<Count>) {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let (reader, expected) = seed(&fixture, count).await;
        let (http, run) = Http::start(&fixture).await;
        (
            Self {
                http,
                fixture,
                reader,
                _run: run,
            },
            expected,
        )
    }

    fn request(&self, route: Route, query: &str) -> RequestBuilder {
        let path = format!("/v1/workspace/overview?{query}");
        match route {
            Route::Native => self
                .http
                .native
                .get(format!(
                    "{}{}?{query}",
                    self.http.url,
                    owner_workspace::PATH
                ))
                .bearer_auth(&self.fixture.owner.access_token),
            Route::OwnerWeb => owner_web_get(&self.http, &self.fixture, &path),
            Route::Browser => browser_get(&self.http, &self.reader, &path),
        }
    }

    async fn read(&self, route: Route, query: &str) -> Value {
        let request = self.request(route, query);
        match route {
            Route::Native => body(request).await["data"].take(),
            _ => get_no_store_data(request).await,
        }
    }

    async fn check_pages(&self, expected: &[Count], limit: usize) -> Vec<(Route, String)> {
        let mut cursors = Vec::new();
        for route in [Route::OwnerWeb, Route::Browser, Route::Native] {
            let query = format!("surface=project_counts&limit={limit}");
            let first = self.read(route, &query).await;
            check_rows(route, &first, expected, 0, limit);
            let overview = self.read(route, "surface=overview").await;
            check_rows(
                route,
                &overview["groups"]["project_counts"],
                expected,
                0,
                20,
            );
            let next = first["next_cursor"].as_str().unwrap();
            let last = self.read(route, &format!("{query}&cursor={next}")).await;
            check_rows(route, &last, expected, limit, limit);
            let back = last["previous_cursor"].as_str().unwrap();
            let previous = self.read(route, &format!("{query}&cursor={back}")).await;
            check_rows(route, &previous, expected, 0, limit);
            cursors.push((route, next.to_owned()));
        }
        cursors
    }

    async fn check_reset(&self, cursors: &[(Route, String)], limit: usize) {
        for (route, cursor) in cursors {
            let query = format!("surface=project_counts&limit={limit}&cursor={cursor}");
            let (status, code) = get_error(self.request(*route, &query)).await;
            assert_eq!(
                (status, code.as_str()),
                (StatusCode::CONFLICT, "CURSOR_RESET"),
                "{route:?}"
            );
        }
    }
}

fn check_rows(route: Route, page: &Value, expected: &[Count], offset: usize, limit: usize) {
    let number = |n: u64| match route {
        Route::Native => json!(n),
        _ => json!(n.to_string()),
    };
    let end = (offset + limit).min(expected.len());
    let rows = page["rows"].as_array().unwrap();
    assert_eq!(page["total"], number(expected.len() as u64), "{route:?}");
    assert_eq!(page["has_more"], end < expected.len());
    assert_eq!(page["next_cursor"].is_string(), end < expected.len());
    assert_eq!(page["previous_cursor"].is_string(), offset > 0);
    assert_eq!(rows.len(), end - offset);
    for (row, (id, count)) in rows.iter().zip(&expected[offset..end]) {
        assert_eq!(
            row["id"], *id,
            "{route:?} at offset {offset}, limit {limit}"
        );
        assert_eq!(row["project_id"], *id);
        assert_eq!(row["ticket_count"], number(*count));
    }
}

#[tokio::test]
async fn project_rank_at_preview_boundary_survives_archive_and_grant_loss() {
    let (reads, mut expected) = Reads::start(21).await;
    let cursors = reads.check_pages(&expected, 20).await;
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id='p02'")
        .execute(&reads.fixture.pool)
        .await
        .unwrap();
    reads.check_reset(&cursors, 20).await;
    expected.remove(1);
    let cursors = reads.check_pages(&expected, 10).await;
    revoke_project_grant(&reads.fixture, &reads.reader, "p01", 1).await;
    let query = "surface=project_counts&limit=50";
    let reduced = reads.read(Route::Browser, query).await;
    check_rows(Route::Browser, &reduced, &expected[1..], 0, 50);
    let original = reads.read(Route::Native, query).await;
    check_rows(Route::Native, &original, &expected, 0, 50);
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=now() WHERE project_id='p01' AND issuer_id=$1")
        .bind(OWNER_ID).execute(&reads.fixture.pool).await.unwrap();
    reads.check_reset(&cursors, 10).await;
    expected.remove(0);
    reads.check_pages(&expected, 10).await;
}

#[tokio::test]
async fn project_rank_at_fifty_uses_natural_names_storage_order_and_updated_counts() {
    let (reads, mut expected) = Reads::start(51).await;
    let cursors = reads.check_pages(&expected, 50).await;
    reads.check_reset(&cursors, 20).await;
    // Both projects have zero open tickets. The earlier stored p51 now wins the tie.
    sqlx::query("UPDATE checklist.projects SET name='Folder 50' WHERE id='p51'")
        .execute(&reads.fixture.pool)
        .await
        .unwrap();
    reads.check_reset(&cursors, 50).await;
    expected.swap(49, 50);
    let cursors = reads.check_pages(&expected, 50).await;
    insert_open_ticket(&reads.fixture, "p50", "one", "SC-1", "queued", "First").await;
    insert_open_ticket(&reads.fixture, "p50", "two", "SC-2", "queued", "Second").await;
    reads.check_reset(&cursors, 50).await;
    let (promoted, _) = expected.pop().unwrap();
    expected.insert(0, (promoted, 2));
    reads.check_pages(&expected, 50).await;
}
