//! CL-410 pending-note observation for every native pickup session (worker,
//! reviewer, orchestrator; Claude and Codex). No note body or acknowledgment.
use super::{
    generation_guard::{decorate_pending_item, pending_notes_envelope},
    inbox_page::Scope,
    pointer::{NotificationRefPayload, seal_notification_ref},
    resume_guidance::{GuidanceFilter, ResumeGuidance, load_access, load_guidance},
    *,
};
use checklist_store_core::AuthError;
use std::sync::OnceLock;
use time::OffsetDateTime;

/// The rows that one project's read inspects, newest first. Past it,
/// `has_more` is true and `session_inbox` holds the rest.
const SCAN_ROWS: usize = 81;
/// Eight items plus one more note to prove `has_more`.
const KEEP_NOTES: usize = 9;
const MAX_ITEMS: usize = 8;
/// The projects that one read inspects. Past it, `has_more` is true.
const MAX_PROJECTS: usize = 16;

/// The inner select uses `deliveries_inbox_idx`, so a project costs at most
/// `SCAN_ROWS + 1` index rows. The outer filters match `session_inbox`.
const ROWS: &str = include_str!("pending_notes.sql");
static ROWS_SQL: OnceLock<String> = OnceLock::new();

/// `ROWS` with its fragments expanded once, not on every tool call.
fn rows_sql() -> &'static str {
    ROWS_SQL.get_or_init(|| {
        ROWS.replace("{INBOX_RECIPIENT}", INBOX_RECIPIENT)
            .replace("{DIRECT}", "scope.project=ANY($4::text[])")
            .replace("{MESSAGE_SUBJECT}", MESSAGE_SUBJECT)
            .replace("{SUBJECT_JOINS}", SUBJECT_JOINS)
    })
}

#[derive(Default)]
struct Observation {
    notes: Vec<(OffsetDateTime, Value)>,
    past_bound: bool,
    skipped_malformed: usize,
    count_system: usize,
}

/// The caller's own selection rules. `eligible_projects` and `designated`
/// come from the live pickup grant, exactly as for `session_inbox`.
pub struct PendingSelection<'a> {
    pub explicit_project: Option<&'a str>,
    pub eligible_projects: &'a [String],
    pub designated: bool,
    pub cursor_key: Option<&'a [u8]>,
}

/// Observes queued deliveries for this exact session and current generation.
/// `None` means nothing to show, or a caller with no pickup scope.
pub async fn pending_notes(
    db: &mut PgConnection,
    caller: &Subject,
    selection: PendingSelection<'_>,
) -> Result<Option<Value>, ReadError> {
    if caller.audience != Audience::Agent || selection.eligible_projects.is_empty() {
        return Ok(None);
    }
    let designation = inbox_projects::designation(db, caller, selection.designated).await?;
    let projects = inbox_projects::select(
        db,
        caller,
        selection.explicit_project,
        selection.eligible_projects,
        selection.designated,
        designation,
    )
    .await;
    let mut projects = match projects {
        Err(ReadError::Auth(AuthError::Store(Error::Unauthorized))) => return Ok(None),
        projects => projects?,
    };
    projects.dedup();
    let mut seen = Observation::for_projects(projects.len());
    let inspected: Vec<String> = projects.iter().take(MAX_PROJECTS).cloned().collect();
    if !inspected.is_empty() {
        let rows = scan(
            db,
            caller,
            &inspected,
            (selection.eligible_projects, designation),
        )
        .await?;
        seen.add_grouped(rows);
    }
    let guidance = load_pending_guidance(
        db,
        caller,
        &inspected,
        selection.eligible_projects,
        designation,
    )
    .await?;
    let roles = seen.current_roles(db, caller).await?;
    let seal = load_seal(db, selection.cursor_key).await?;
    Ok(seen.finish(caller, seal, &roles, &guidance))
}

async fn load_pending_guidance(
    db: &mut PgConnection,
    caller: &Subject,
    inspected: &[String],
    eligible_projects: &[String],
    designation: Option<(Uuid, i64)>,
) -> Result<ResumeGuidance, ReadError> {
    if caller.generation <= 1 || inspected.is_empty() {
        return Ok(ResumeGuidance::default());
    }
    let scope = Scope::new(caller, inspected, eligible_projects, designation);
    let access = load_access(db, &scope).await?;
    load_guidance(
        db,
        &scope,
        &access,
        GuidanceFilter {
            task_id: None,
            triage_id: None,
            attempt_id: None,
            include_native_recovery: false,
        },
    )
    .await
}

async fn load_seal<'a>(
    db: &mut PgConnection,
    cursor_key: Option<&'a [u8]>,
) -> Result<Option<(Uuid, i64, &'a [u8])>, ReadError> {
    let Some(key) = cursor_key else {
        return Ok(None);
    };
    let (incarnation, now): (Uuid, i64) = sqlx::query_as(
        "SELECT incarnation, EXTRACT(EPOCH FROM statement_timestamp())::bigint
         FROM checklist.installation",
    )
    .fetch_one(db)
    .await?;
    Ok(Some((incarnation, now, key)))
}

async fn scan(
    db: &mut PgConnection,
    caller: &Subject,
    projects: &[String],
    (eligible, designation): (&[String], Option<(Uuid, i64)>),
) -> Result<Vec<(String, OffsetDateTime, String, Value)>, ReadError> {
    let limit = i64::try_from(SCAN_ROWS + 1).unwrap_or(i64::MAX);
    Ok(sqlx::query_as(rows_sql())
        .bind(projects)
        .bind(caller.id.as_str())
        .bind(caller.generation)
        .bind(eligible)
        .bind(designation.map(|d| d.0))
        .bind(designation.map(|d| d.1))
        .bind(limit)
        .fetch_all(&mut *db)
        .await?)
}

impl Observation {
    async fn current_roles(
        &mut self,
        db: &mut PgConnection,
        caller: &Subject,
    ) -> Result<ReplyRoles, ReadError> {
        self.notes.sort_by_key(|note| std::cmp::Reverse(note.0));
        let visible = self.notes.iter().take(MAX_ITEMS).filter_map(|(_, v)| {
            Some((
                v["project_id"].as_str()?,
                v["message_id"].as_str()?,
                v.get("_expected_response")?,
            ))
        });
        ReplyRoles::load(db, caller.id.as_str(), caller.generation, visible)
            .await
            .map_err(Into::into)
    }

    fn for_projects(count: usize) -> Self {
        Self {
            past_bound: count > MAX_PROJECTS,
            ..Self::default()
        }
    }

    fn add_grouped(&mut self, rows: Vec<(String, OffsetDateTime, String, Value)>) {
        let mut iter = rows.into_iter().peekable();
        while let Some((project, created, class, item)) = iter.next() {
            let rest = std::iter::from_fn(|| iter.next_if(|r| r.0 == project))
                .map(|(_, c, k, v)| (c, k, v));
            let batch: Vec<_> = std::iter::once((created, class, item))
                .chain(rest)
                .collect();
            self.add(batch);
        }
    }

    fn add(&mut self, mut rows: Vec<(OffsetDateTime, String, Value)>) {
        self.past_bound |= rows.len() > SCAN_ROWS;
        rows.truncate(SCAN_ROWS);
        let count = |class: &str| rows.iter().filter(|row| row.1 == class).count();
        self.skipped_malformed += count("malformed");
        self.count_system += count("system");
        let mut notes = rows.into_iter().filter(|row| row.1 == "note");
        let kept = notes.by_ref().take(KEEP_NOTES);
        self.notes
            .extend(kept.map(|(created, _, item)| (created, item)));
        self.past_bound |= notes.next().is_some();
    }

    fn finish(
        self,
        caller: &Subject,
        seal: Option<(Uuid, i64, &[u8])>,
        roles: &ReplyRoles,
        guidance: &ResumeGuidance,
    ) -> Option<Value> {
        let has_more = self.past_bound || self.notes.len() > MAX_ITEMS;
        let items: Vec<Value> = self
            .notes
            .into_iter()
            .take(MAX_ITEMS)
            .map(|(_, mut item)| {
                attach_pointer(&mut item, caller, seal, roles);
                item
            })
            .collect();
        pending_notes_envelope(
            items,
            has_more,
            (self.skipped_malformed, self.count_system),
            guidance,
        )
    }
}

fn attach_pointer(
    item: &mut Value,
    caller: &Subject,
    seal: Option<(Uuid, i64, &[u8])>,
    roles: &ReplyRoles,
) {
    let id = caller.id.as_str();
    let [Some(p), Some(d), Some(m)] = ["project_id", "delivery_id", "message_id"]
        .map(|key| item[key].as_str().map(str::to_owned))
    else {
        return;
    };
    let payload = NotificationRefPayload {
        p: p.clone(),
        d: d.clone(),
        m: m.clone(),
        g: caller.generation,
    };
    let token =
        seal.and_then(|(inc, now, key)| seal_notification_ref(inc, id, now, key, &payload).ok());
    decorate_pending_item(item, id, roles.get(&p, &m).as_slice(), (&p, &d), token);
}

pub use checklist_domain::communication::inbox_projection::{
    attach_pending_notes, pending_notes_unavailable,
};

#[cfg(test)]
use checklist_domain::communication::inbox_projection::pickup_line;

#[cfg(test)]
mod tests;
