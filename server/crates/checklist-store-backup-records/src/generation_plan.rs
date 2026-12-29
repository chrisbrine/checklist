use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

const INVENTORY_PAGE: i64 = 128;

#[derive(Clone, Copy, Serialize)]
pub enum Selection {
    Complete,
    IncludeIncomplete,
    IncompleteOnly,
    Automatic(Uuid),
}

#[derive(sqlx::FromRow)]
pub(super) struct Generation {
    id: String,
    revision: i64,
    state: String,
    created_at: OffsetDateTime,
    digest: Option<Vec<u8>>,
    pinned: bool,
    protection: Option<UpgradeProtection>,
    in_use: bool,
    direct_capture: bool,
    verified: bool,
    locator: Option<Value>,
}

#[derive(Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub(super) enum UpgradeProtection {
    Current,
    Prepared,
    Historical,
}

#[derive(Serialize)]
pub(super) struct Decision {
    pub(super) backup_id: String,
    pub(super) revision: i64,
    state: String,
    manifest_sha256: Option<String>,
    upgrade_protection: Option<UpgradeProtection>,
    keep_reasons: Vec<&'static str>,
    pub(super) prune: bool,
}

pub(super) struct Plan {
    selection: Selection,
    keep_count: i32,
    newest: i32,
    cursor: Option<(OffsetDateTime, String)>,
    pub(super) digest: Digest,
    pub(super) capture_active: bool,
    total: usize,
    complete: usize,
    prune: usize,
}

impl Plan {
    pub(super) async fn new(db: &mut PgConnection, selection: Selection) -> Result<Self, Error> {
        let keep_count = keep_count(db).await?;
        let capture_active: bool = sqlx::query_scalar(include_str!("capture_active.sql"))
            .fetch_one(db)
            .await?;
        Ok(Self {
            selection,
            keep_count,
            newest: 0,
            cursor: None,
            digest: Digest::canonical(&(
                "backup-retention-count",
                keep_count,
                selection,
                capture_active,
            ))?,
            capture_active,
            total: 0,
            complete: 0,
            prune: 0,
        })
    }

    pub(super) async fn next_page(
        &mut self,
        db: &mut PgConnection,
    ) -> Result<Vec<Generation>, Error> {
        let (created, id) = self
            .cursor
            .as_ref()
            .map_or((None, None), |(time, id)| (Some(*time), Some(id.as_str())));
        let page: Vec<Generation> = sqlx::query_as(include_str!("generation_page.sql"))
            .bind(created)
            .bind(id)
            .bind(INVENTORY_PAGE)
            .fetch_all(db)
            .await?;
        if let Some(last) = page.last() {
            self.cursor = Some((last.created_at, last.id.clone()));
        }
        Ok(page)
    }

    pub(super) fn decide(&mut self, row: Generation) -> Result<(Decision, Option<Value>), Error> {
        let complete = row.state == "complete";
        let reasons = self.keep_reasons(&row, complete);
        let prune = reasons.is_empty();
        let decision = Decision {
            backup_id: row.id,
            revision: row.revision,
            state: row.state,
            manifest_sha256: row
                .digest
                .map(|bytes| Digest::from_slice(&bytes).map(|d| d.to_string()))
                .transpose()?,
            upgrade_protection: row.protection,
            keep_reasons: reasons,
            prune,
        };
        self.digest = Digest::canonical(&(self.digest, &decision, &row.locator))?;
        self.total += 1;
        self.complete += usize::from(complete);
        self.prune += usize::from(prune);
        Ok((decision, row.locator))
    }

    fn keep_reasons(&mut self, row: &Generation, complete: bool) -> Vec<&'static str> {
        let mut reasons = Vec::new();
        if row.verified && self.newest < self.keep_count {
            self.newest += 1;
            reasons.push("newest");
        }
        self.push_state_reasons(row, complete, &mut reasons);
        if row.protection.is_some() {
            reasons.push("protected_upgrade");
        }
        if row.pinned {
            reasons.push("owner_pinned");
        }
        if row.in_use {
            reasons.push("in_use");
        }
        if self.capture_active || row.direct_capture {
            reasons.push("backup_capture_active");
        }
        if row.locator.is_none() {
            reasons.push("exact_locator_unavailable");
        }
        reasons
    }

    fn push_state_reasons(
        &self,
        row: &Generation,
        complete: bool,
        reasons: &mut Vec<&'static str>,
    ) {
        if complete && !row.verified {
            reasons.push("verification_unavailable");
        }
        if complete && matches!(self.selection, Selection::IncompleteOnly) {
            reasons.push("complete_receipt");
        }
        if !complete
            && matches!(
                self.selection,
                Selection::Complete | Selection::Automatic(_)
            )
        {
            reasons.push("unrecorded_or_incomplete");
        }
    }

    fn summary(&self) -> Value {
        json!({
            "preview_sha256":self.digest,"snapshot_count":self.total,"complete_count":self.complete,
            "incomplete_count":self.total-self.complete,"prune_count":self.prune,
            "retained_count":self.total-self.prune,"backup_keep_count":self.keep_count,
            "physical_space_freed":null,
        })
    }
}

/// Stream public decisions to the preview receipt writer, then return counts
/// and the exact reviewed digest. The caller keeps a consistent transaction
/// open for the complete scan and only publishes the receipt after success.
pub async fn scan_prune_preview(
    db: &mut PgConnection,
    selection: Selection,
    mut emit: impl AsyncFnMut(&mut PgConnection, Value) -> Result<(), Error>,
) -> Result<Value, Error> {
    let mut plan = Plan::new(db, selection).await?;
    loop {
        let page = plan.next_page(db).await?;
        if page.is_empty() {
            return Ok(plan.summary());
        }
        for row in page {
            let (decision, _) = plan.decide(row)?;
            emit(
                db,
                serde_json::to_value(decision).map_err(|_| Error::Conflict)?,
            )
            .await?;
        }
    }
}

/// Collect the preview when the caller needs an in-memory response.
pub async fn prune_preview(db: &mut PgConnection, selection: Selection) -> Result<Value, Error> {
    let mut decisions = Vec::new();
    let mut summary = scan_prune_preview(db, selection, async |_, decision| {
        decisions.push(decision);
        Ok(())
    })
    .await?;
    summary["snapshots"] = Value::Array(decisions);
    Ok(summary)
}

pub async fn keep_count(db: &mut PgConnection) -> Result<i32, Error> {
    Ok(
        sqlx::query_scalar("SELECT backup_keep_count FROM checklist.installation WHERE singleton")
            .fetch_one(db)
            .await?,
    )
}
