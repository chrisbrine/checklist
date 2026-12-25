//! CL-734: ticket rows show the active attempt's resource wait and progress.
//!
//! Real `work_checkpoint`, `work_takeover`, `work_release` and `work_submit` commands run on a
//! disposable PostgreSQL 19 board. After each, the owner (Mac) summary page, the browser-reader
//! ticket page and the browser Triage member page must agree: the fields come only from the
//! active attempt, clear when it ends or changes hands, and leave status and counts alone.
use super::*;
use crate::reader::{LOGIN, ORIGIN, Reader, enroll};
use checklist_domain::{browser_selector, identity::BrowserCapability};
use checklist_store_project_service::projects::ticket_page;
use checklist_store_projects::ReadState;
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{
        BrowserBody, BrowserReadSpec, BrowserRequest,
        browser_protocol::{ReadKind, ReadPath, ReadQuery},
    },
};

const TASK: &str = "active-rows";
const TRIAGE: &str = "active-rows-plan";

pub(crate) async fn active_attempt_rows() {
    let c = Case::new().await;
    // A question ticket accepts the decision evidence that `submit_as` hands in.
    super::stale_claim::question(&c, TASK).await;
    seed_triage(&c).await;
    let reader = enroll(&c.fixture).await;
    let rows = Rows {
        c: &c,
        reader: &reader,
    };
    rows.read().await.assert_cleared("queued");
    let revision = checkpoints_update_and_clear_the_wait(&rows).await;
    let revision = takeover_and_release_clear_the_fields(&rows, revision).await;
    submit_from_fresh_claim(&c, &rows, revision).await;
}

/// A wait and progress appear, the next checkpoint without a wait clears it, long progress is
/// truncated with its flag, and none of it moves the status or the category counts.
async fn checkpoints_update_and_clear_the_wait(rows: &Rows<'_>) -> i64 {
    let c = rows.c;
    let first = c.claim(0, PROJECT, TASK, None).await.unwrap();
    let claimed = rows.read().await;
    claimed.assert_cleared("active");
    checkpoint(
        c,
        (0, &first),
        "Building  the\nwarm tree",
        Some("capture window"),
    )
    .await;
    let waiting = rows.read().await;
    waiting.assert_active(Some("capture window"), "Building the warm tree", false);
    waiting.assert_same_counts(&claimed);
    checkpoint(c, (0, &first), "Captured; running checks", None).await;
    let resumed = rows.read().await;
    resumed.assert_active(None, "Captured; running checks", false);
    resumed.assert_same_counts(&claimed);
    let long = format!("{} tail", "é".repeat(200));
    checkpoint(c, (0, &first), &long, Some(" build\twindow ")).await;
    let truncated = rows.read().await;
    truncated.assert_active(Some("build window"), &"é".repeat(200), true);
    truncated.revision()
}

/// A takeover starts a new attempt without the old text; a release leaves no active attempt.
async fn takeover_and_release_clear_the_fields(rows: &Rows<'_>, revision: i64) -> i64 {
    let c = rows.c;
    let taken = take_over(c, revision).await;
    rows.read().await.assert_cleared("active");
    checkpoint(
        c,
        (1, &taken),
        "Rebuilding after takeover",
        Some("capture window"),
    )
    .await;
    let retaken = rows.read().await;
    retaken.assert_active(Some("capture window"), "Rebuilding after takeover", false);
    release(c, &taken).await;
    let released = rows.read().await;
    released.assert_cleared("queued");
    released.revision()
}

async fn submit_from_fresh_claim(c: &Case, rows: &Rows<'_>, revision: i64) {
    let args = json!({"task_id":TASK,"expected_revision":revision});
    let last = c
        .command(2, PROJECT, "work_claim", args, None)
        .await
        .unwrap();
    checkpoint(c, (2, &last), "Ready for review", Some("capture window")).await;
    rows.read()
        .await
        .assert_active(Some("capture window"), "Ready for review", false);
    super::stale_claim::submit_as(c, 2, TASK, &last)
        .await
        .unwrap();
    rows.read().await.assert_cleared("review");
}

/// A live Triage orchestrated by agent 3, so worker claims keep the ticket a member.
async fn seed_triage(c: &Case) {
    let generation: i64 = c.agents[3].session.issuer_generation.parse().unwrap();
    sqlx::query(
        "WITH plan AS (
           INSERT INTO checklist.triages(project_id,id,key,revision,name)
           VALUES($1,$2,'ID-T7',1,'Active rows') RETURNING project_id,id
         ), member AS (
           INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
           SELECT project_id,'active-rows-member',1,id,$3,clock_timestamp() FROM plan
         )
         INSERT INTO checklist.triage_orchestrations
             (project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at)
         SELECT project_id,'active-rows-orchestration',1,id,$4,$5,'active',clock_timestamp() FROM plan",
    )
    .bind(PROJECT)
    .bind(TRIAGE)
    .bind(TASK)
    .bind(c.session(3))
    .bind(generation)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
}

async fn checkpoint(c: &Case, (actor, claim): (usize, &Value), progress: &str, wait: Option<&str>) {
    let mut args = holder(claim);
    args["progress"] = json!(progress);
    if let Some(wait) = wait {
        args["waiting_for_resource"] = json!(wait);
    }
    c.command(actor, PROJECT, "work_checkpoint", args, None)
        .await
        .unwrap();
}

async fn take_over(c: &Case, revision: i64) -> Value {
    let args =
        json!({"task_id":TASK,"expected_revision":revision,"reason":"Earlier holder unavailable"});
    c.command(1, PROJECT, "work_takeover", args, None)
        .await
        .unwrap()
}

async fn release(c: &Case, claim: &Value) {
    let mut args = holder(claim);
    args["reason"] = json!("Paused for the capture window");
    c.command(1, PROJECT, "work_release", args, None)
        .await
        .unwrap();
}

struct Rows<'a> {
    c: &'a Case,
    reader: &'a Reader,
}

/// One observation of the ticket on every row projection plus the browser category counts.
struct Seen {
    owner: Value,
    browser: Value,
    member: Value,
    counts: Value,
}

impl Rows<'_> {
    async fn read(&self) -> Seen {
        let owner = self.owner_row().await;
        let page = self.browser(ReadKind::Tickets, None).await;
        let browser = page["tickets_page"]["units"]
            .as_array()
            .unwrap()
            .iter()
            .find(|unit| unit["kind"] == "ticket" && unit["ticket"]["id"] == TASK)
            .map(|unit| unit["ticket"].clone())
            .expect("browser ticket unit");
        let members = self
            .browser(ReadKind::Triages, Some(&format!("triage_id={TRIAGE}")))
            .await;
        let member = members["rows"][0].clone();
        assert_eq!(member["id"], TASK, "{members}");
        let counts = page["tickets_page"]["counts"].clone();
        Seen {
            owner,
            browser,
            member,
            counts,
        }
    }

    async fn owner_row(&self) -> Value {
        let key = [9u8; 32];
        let grants = [(PROJECT.to_owned(), 1_i64)];
        let state = ReadState {
            binding: json!("cl734-rows"),
            key: &key,
            owner: true,
            grants: &grants,
        };
        let view = json!({"surface":"tickets","status_filter":"all","tag_filter":"all",
            "group_by":"status","order_by":"manual"});
        let args = json!({"view":view,"http_summary":""});
        let mut tx = self.c.fixture.pool.begin().await.unwrap();
        let (page, _) = ticket_page::page(&mut tx, Some(PROJECT), &args, &state)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let tasks = page["tickets_page"]["tasks"].as_array().unwrap();
        tasks
            .iter()
            .find(|row| row["id"] == TASK)
            .cloned()
            .expect("owner summary row")
    }

    async fn browser(&self, kind: ReadKind, query: Option<&str>) -> Value {
        let selector = browser_selector::encode(PROJECT).unwrap();
        let query = ReadQuery::parse(kind, query).unwrap();
        let spec = BrowserReadSpec {
            path: ReadPath {
                kind,
                project: Some(&selector),
                object: None,
                item: None,
            },
            query: &query,
            capability: BrowserCapability::TicketsRead,
            validator: None,
            draft_readiness: |_, _, _, _| Box::pin(async { Ok(true) }),
        };
        let request = BrowserRequest {
            access: self.reader.credentials.access_token.clone(),
            login: LOGIN.into(),
            origin: ORIGIN.into(),
            session: self.reader.session.clone(),
        };
        let access = self.c.fixture.service.project_access();
        let response = access
            .browser_rich(request, &CursorKey::new(1, [77; 32]), spec)
            .await;
        match response.unwrap().body {
            BrowserBody::Json(body) => body["data"].clone(),
            BrowserBody::Text(_) => panic!("expected a JSON browser page"),
        }
    }
}

impl Seen {
    fn rows(&self) -> [(&'static str, &Value); 3] {
        [
            ("owner", &self.owner),
            ("browser", &self.browser),
            ("member", &self.member),
        ]
    }

    fn revision(&self) -> i64 {
        self.owner["revision"].as_i64().expect("owner revision")
    }

    fn assert_active(&self, wait: Option<&str>, progress: &str, truncated: bool) {
        for (name, row) in self.rows() {
            assert_eq!(row["status_category"], "active", "{name}");
            assert_eq!(row["waiting_for_resource"].as_str(), wait, "{name}");
            assert_eq!(row["active_progress"].as_str(), Some(progress), "{name}");
            let flag = row["active_progress_truncated"].as_bool();
            assert_eq!(flag.unwrap_or(false), truncated, "{name}");
        }
        assert_eq!(self.browser["active_progress_truncated"], truncated);
        assert_eq!(self.member["active_progress_truncated"], truncated);
    }

    fn assert_cleared(&self, category: &str) {
        const FIELDS: [&str; 3] = [
            "waiting_for_resource",
            "active_progress",
            "active_progress_truncated",
        ];
        for (name, row) in self.rows() {
            assert_eq!(row["status_category"], category, "{name}");
            let present: Vec<_> = FIELDS
                .iter()
                .filter(|field| !row[**field].is_null())
                .collect();
            assert!(present.is_empty(), "{name} {present:?}: {row}");
        }
    }

    /// A wait or progress change is not a status change: totals stay exactly the same.
    fn assert_same_counts(&self, before: &Self) {
        assert_eq!(self.counts, before.counts);
        assert_eq!(self.owner["status_id"], before.owner["status_id"]);
    }
}
