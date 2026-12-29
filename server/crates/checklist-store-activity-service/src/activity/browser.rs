use super::{ActivitySubject, Coverage, Cursor, PAGE_ROWS, stream::PageScan};
use checklist_domain::identity::{
    Audience, BROWSER_PROJECT_LIMIT, BrowserCapability, browser_capabilities_valid,
    identifier_valid,
};
use checklist_store_activity::ticket_deltas;
use checklist_store_core::Error;
use serde::Serialize;
use sqlx::PgConnection;

pub(super) struct BrowserChange<'a> {
    pub sequence: i64,
    pub project: &'a str,
    pub projections: &'a [String],
    pub tickets: &'a [(String, Option<i64>)],
    pub reserved_bytes: usize,
}

type Project = (String, i64, Vec<BrowserCapability>);

// Browser event coverage stays within the native coverage ceiling (CL-592).
const _: () = assert!(BROWSER_PROJECT_LIMIT <= super::MAX_PROJECTS);

/// The event scope plus every project the reader can see (`visible`, project
/// and grant generation), so a change in the visible set, even among projects
/// without `events_read`, changes the stream authority and resets the stream.
#[derive(Clone, Serialize)]
pub(super) struct BrowserCoverage {
    projects: Vec<Project>,
    selector: Option<String>,
    visible: Vec<(String, i64)>,
}

impl Coverage {
    pub fn browser(
        subject: ActivitySubject,
        mut projects: Vec<Project>,
        selector: Option<&str>,
        mut visible: Vec<(String, i64)>,
    ) -> Result<Self, Error> {
        projects.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        visible.sort_unstable();
        if subject.audience() != Audience::Browser
            || projects.len() > BROWSER_PROJECT_LIMIT
            || visible.len() > BROWSER_PROJECT_LIMIT
            || projects.windows(2).any(|pair| pair[0].0 == pair[1].0)
            || projects.iter().any(|(id, generation, capabilities)| {
                !identifier_valid(id)
                    || *generation < 1
                    || !browser_capabilities_valid(capabilities)
                    || !capabilities.contains(&BrowserCapability::EventsRead)
                    || selector.is_some_and(|selector| selector != id)
            })
        {
            return Err(Error::Unauthorized);
        }
        Ok(Self {
            subject,
            projects: projects
                .iter()
                .map(|(id, generation, _)| (id.clone(), *generation))
                .collect(),
            designation: None,
            browser: Some(BrowserCoverage {
                projects,
                selector: selector.map(str::to_owned),
                visible,
            }),
        })
    }
}

pub(super) async fn scan(
    db: &mut PgConnection,
    scope: &BrowserCoverage,
    cursor: &Cursor<'_>,
    after: i64,
    head: i64,
    replaying: bool,
) -> Result<PageScan, Error> {
    if head <= after {
        let mut scan = PageScan::new(after, true);
        scan.complete_observation = true;
        return Ok(scan);
    }
    let Some((min_at, max_at)) = checklist_store_events::event_time_bounds(db, after, head).await?
    else {
        return Ok(PageScan::new(after, true));
    };
    let ids = |capability| {
        scope
            .projects
            .iter()
            .filter(|(_, _, caps)| caps.contains(&capability))
            .map(|(id, _, _)| id.as_str())
            .collect::<Vec<_>>()
    };
    use BrowserCapability::*;
    let projects = ids(ProjectsRead);
    let needs_you = ids(NeedsYouRead);
    let media = ids(MediaRead);
    let base_rows = sqlx::query_as::<_, BrowserRow>(CHANGES)
        .bind(after)
        .bind(head)
        .bind(PAGE_ROWS)
        .bind(&projects)
        .bind(ids(TicketsRead))
        .bind(ids(EpicsRead))
        .bind(ids(TicketDetailRead))
        .bind(&needs_you)
        .bind(ids(AgentsRead))
        .bind(&min_at)
        .bind(&max_at)
        .fetch_all(&mut *db)
        .await?;
    let media_rows = if media.is_empty() && needs_you.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as::<_, BrowserRow>(MEDIA_CHANGES)
            .bind(after)
            .bind(head)
            .bind(PAGE_ROWS)
            .bind(&projects)
            .bind(&needs_you)
            .bind(&media)
            .bind(&min_at)
            .bind(&max_at)
            .fetch_all(&mut *db)
            .await?
    };
    emit_merged(base_rows, media_rows, cursor, (after, head), replaying)
}

const ORDER: &str =
    "projects tickets triages epics policy taxonomy needs_you agents received history media";

fn merge_projs(dst: &mut Vec<String>, src: &[String]) {
    for n in src {
        if !dst.contains(n) {
            dst.push(n.clone());
        }
    }
    dst.sort_by_key(|n| ORDER.split(' ').position(|p| p == n).unwrap_or(11));
}

fn merge_rows(
    base: Vec<BrowserRow>,
    media: Vec<BrowserRow>,
    head: i64,
) -> (i64, std::collections::BTreeMap<i64, BrowserRow>) {
    let cap = |r: &[BrowserRow]| {
        if r.len() as i64 >= PAGE_ROWS {
            r.last().map_or(head, |x| x.seq)
        } else {
            head
        }
    };
    let cutoff = cap(&base).min(cap(&media));
    let mut merged: std::collections::BTreeMap<i64, BrowserRow> = base
        .into_iter()
        .filter(|r| r.seq <= cutoff)
        .map(|r| (r.seq, r))
        .collect();
    for row in media.into_iter().filter(|r| r.seq <= cutoff) {
        merged
            .entry(row.seq)
            .and_modify(|e| merge_projs(&mut e.projections, &row.projections))
            .or_insert(row);
    }
    (cutoff, merged)
}

fn emit_merged(
    base: Vec<BrowserRow>,
    media: Vec<BrowserRow>,
    cursor: &Cursor<'_>,
    (after, head): (i64, i64),
    replaying: bool,
) -> Result<PageScan, Error> {
    let (cutoff, merged) = merge_rows(base, media, head);
    let (mut result, reserve, mut emitted) = (
        PageScan::new(after, true),
        if replaying { 8192 } else { 0 },
        0,
    );
    let total_merged = merged.len() as i64;
    for row in merged.into_values() {
        if emitted >= PAGE_ROWS {
            result.truncated = true;
            return Ok(result);
        }
        result.record_observed(Some(&row.project_id));
        let tickets = ticket_deltas(
            &row.projections,
            row.ticket_ids.as_deref(),
            row.entity_revision,
        );
        let change = BrowserChange {
            sequence: row.seq,
            project: &row.project_id,
            projections: &row.projections,
            tickets: &tickets,
            reserved_bytes: reserve,
        };
        if !result.browser_change(change, cursor)? {
            return Ok(result);
        }
        emitted += 1;
    }
    if cutoff < head {
        result.truncated = true;
        result.position = result.position.max(cutoff);
    } else if total_merged == head - after {
        result.complete_observation = true;
    }
    Ok(result)
}

#[derive(sqlx::FromRow)]
struct BrowserRow {
    seq: i64,
    project_id: String,
    projections: Vec<String>,
    ticket_ids: Option<Vec<String>>,
    entity_revision: Option<i64>,
}

const CHANGES: &str = concat!(
    include_str!("browser_changes_head.sql"),
    include_str!("request_event.sql"),
    include_str!("../../../checklist-store-core/src/response_proof.sql"),
    include_str!("browser_changes_mid.sql"),
    include_str!("../../../checklist-store-core/src/readable_request.sql"),
    include_str!("browser_changes_history.sql"),
    include_str!("../../../checklist-store-core/src/visible_note.sql"),
    include_str!("browser_changes_tail.sql"),
);

const MEDIA_CHANGES: &str = include_str!("browser_media_changes.sql");
