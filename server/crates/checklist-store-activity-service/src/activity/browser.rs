use super::{ActivitySubject, Coverage, Cursor, PAGE_ROWS, stream::PageScan};

pub(super) struct BrowserChange<'a> {
    pub sequence: i64,
    pub project: &'a str,
    pub projections: &'a [String],
    pub ticket: Option<(&'a str, Option<i64>)>,
    pub reserved_bytes: usize,
}

pub(super) fn ticket_delta_json(id: &str, rev: Option<i64>) -> serde_json::Value {
    match rev {
        Some(rev) => serde_json::json!([{"id": id, "revision": rev.to_string()}]),
        None => serde_json::json!([{"id": id}]),
    }
}
use checklist_domain::identity::{
    Audience, BROWSER_PROJECT_LIMIT, BrowserCapability, browser_capabilities_valid,
    identifier_valid,
};
use checklist_store_core::Error;
use serde::Serialize;
use sqlx::PgConnection;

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
        return Ok(PageScan::new(after, true));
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
        .bind(after).bind(head).bind(PAGE_ROWS).bind(&projects)
        .bind(ids(TicketsRead)).bind(ids(EpicsRead)).bind(ids(TicketDetailRead))
        .bind(&needs_you).bind(ids(AgentsRead)).bind(&min_at).bind(&max_at)
        .fetch_all(&mut *db).await?;
    let media_rows = if media.is_empty() && needs_you.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as::<_, BrowserRow>(MEDIA_CHANGES)
            .bind(after).bind(head).bind(PAGE_ROWS).bind(&projects)
            .bind(&needs_you).bind(&media).bind(&min_at).bind(&max_at)
            .fetch_all(&mut *db).await?
    };
    emit_merged(base_rows, media_rows, cursor, (after, head), replaying)
}

const ORDER: &str = "projects tickets triages epics policy taxonomy needs_you agents received history media";

fn merge_projs(dst: &mut Vec<String>, src: &[String]) {
    for n in src {
        if !dst.contains(n) { dst.push(n.clone()); }
    }
    dst.sort_by_key(|n| ORDER.split(' ').position(|p| p == n).unwrap_or(11));
}

fn emit_merged(
    base: Vec<BrowserRow>,
    media: Vec<BrowserRow>,
    cursor: &Cursor<'_>,
    (after, head): (i64, i64),
    replaying: bool,
) -> Result<PageScan, Error> {
    let cap = |r: &[BrowserRow]| if r.len() as i64 >= PAGE_ROWS { r.last().map_or(head, |x| x.seq) } else { head };
    let cutoff = cap(&base).min(cap(&media));
    let mut merged: std::collections::BTreeMap<i64, BrowserRow> =
        base.into_iter().filter(|r| r.seq <= cutoff).map(|r| (r.seq, r)).collect();
    for row in media.into_iter().filter(|r| r.seq <= cutoff) {
        merged.entry(row.seq).and_modify(|e| merge_projs(&mut e.projections, &row.projections)).or_insert(row);
    }
    let (mut result, reserve, mut emitted) = (PageScan::new(after, true), if replaying { 8192 } else { 0 }, 0);
    for row in merged.into_values() {
        if emitted >= PAGE_ROWS {
            result.mark_truncated(after);
            return Ok(result);
        }
        let ticket = ticket_delta(
            &row.projections,
            row.ticket_id.as_deref(),
            row.entity_revision,
        );
        let change = BrowserChange {
            sequence: row.seq,
            project: &row.project_id,
            projections: &row.projections,
            ticket,
            reserved_bytes: reserve,
        };
        if !result.browser_change(change, cursor)? {
            return Ok(result);
        }
        emitted += 1;
    }
    if cutoff < head {
        result.mark_truncated(cutoff);
    }
    Ok(result)
}

#[derive(sqlx::FromRow)]
struct BrowserRow {
    seq: i64,
    project_id: String,
    projections: Vec<String>,
    ticket_id: Option<String>,
    entity_revision: Option<i64>,
}

fn ticket_delta<'a>(
    projections: &[String],
    ticket_id: Option<&'a str>,
    entity_revision: Option<i64>,
) -> Option<(&'a str, Option<i64>)> {
    let has_tickets = projections.iter().any(|name| name == "tickets");
    if has_tickets {
        ticket_id
            .filter(|id| identifier_valid(id))
            .map(|id| (id, entity_revision.filter(|rev| *rev > 0)))
    } else {
        None
    }
}

const CHANGES: &str = concat!(
    "SELECT e.seq,e.project_id::text AS project_id,classes.projections,
            CASE WHEN e.entity_kind IN ('task','ticket') AND EXISTS (
              SELECT 1 FROM checklist.tickets t
              WHERE (t.project_id,t.id)=(e.project_id,e.entity_id) AND NOT t.purged
            ) THEN e.entity_id::text END AS ticket_id,
            e.entity_revision
     FROM checklist.events e CROSS JOIN LATERAL (
       SELECT array_agg(name ORDER BY ordinal) AS projections FROM (VALUES
         (1,'projects',e.project_id=ANY($4::text[]) AND e.entity_kind='project'),
         (2,'tickets',(e.project_id=ANY($5::text[]) AND e.entity_kind IN ('task','ticket','status','tag','triage','epic','group'))
           OR (e.project_id=ANY($7::text[]) AND e.entity_kind IN ('task','ticket','attachment','object','attempt','review','review_request','manifest','finding','relation'))),
         (3,'triages',e.project_id=ANY($5::text[]) AND (e.entity_kind IN ('triage','group','status')
            OR (e.entity_kind IN ('task','ticket') AND EXISTS (SELECT FROM checklist.triage_memberships tm
                WHERE tm.project_id=e.project_id AND tm.task_id=e.entity_id)))),
         (4,'epics',e.project_id=ANY($6::text[]) AND e.entity_kind IN ('task','ticket','epic','group')),
         (5,'policy',e.project_id=ANY($4::text[]) AND e.entity_kind IN ('policy','project')),
         (6,'taxonomy',e.project_id=ANY($4::text[]) AND e.entity_kind IN ('status','tag','taxonomy')),
         (7,'needs_you',e.project_id=ANY($8::text[]) AND
             (e.entity_kind IN ('request','human_request','media_round','media_item','task','ticket')
              OR (e.entity_kind IN ('delivery','message','attachment','object','review','review_request','manifest','finding') AND ",
    include_str!("request_event.sql"),
    include_str!("../../../checklist-store-core/src/response_proof.sql"),
    " GROUP BY a.id HAVING count(*)=1 AND min(m.id::text)=CASE WHEN e.entity_kind='message' THEN e.entity_id
          ELSE (SELECT d.message_id FROM checklist.deliveries d WHERE (d.project_id,d.id)=(e.project_id,e.entity_id)) END)
       ELSE true END AND ",
    include_str!("../../../checklist-store-core/src/readable_request.sql"),
    ")))),
         (8,'agents',e.project_id=ANY($9::text[]) AND e.entity_kind IN ('session','machine','project','task','ticket','delivery')),
         (9,'received',e.project_id=ANY($9::text[]) AND (e.entity_kind IN ('task','ticket')
           OR (e.entity_kind IN ('delivery','message') AND EXISTS (SELECT FROM checklist.agents_received_rows received
             WHERE received.project_id=e.project_id AND received.visible
               AND (received.message_id=e.entity_id OR received.sort_id='d:'||e.entity_id))))),
         (10,'history',e.project_id=ANY($7::text[]) AND (
           (e.entity_kind IN ('task','ticket') AND e.visibility IN ('project','owner') AND EXISTS (
             SELECT FROM checklist.tickets t WHERE (t.project_id,t.id)=(e.project_id,e.entity_id)
               AND NOT t.trashed AND NOT t.purged))
           OR (e.entity_kind IN ('message','delivery') AND EXISTS (
             SELECT FROM checklist.messages m
             JOIN checklist.tickets t ON (t.project_id,t.id)=(m.project_id,m.task_id)
               AND NOT t.trashed AND NOT t.purged
             LEFT JOIN checklist.conversations c ON (c.project_id,c.id)=(m.project_id,m.conversation_id)
             WHERE m.project_id=e.project_id AND m.id=CASE WHEN e.entity_kind='message' THEN e.entity_id
               ELSE (SELECT d.message_id FROM checklist.deliveries d WHERE (d.project_id,d.id)=(e.project_id,e.entity_id)) END
               AND ",
    include_str!("../../../checklist-store-core/src/owner_visible_message.sql"),
    " AND ",
    include_str!("../../../checklist-store-core/src/browser_history_message.sql"),
    "))))
       ) AS candidate(ordinal,name,allowed) WHERE allowed
     ) classes
     WHERE e.occurred_at>=$10::timestamptz AND e.occurred_at<=$11::timestamptz
       AND e.seq>$1 AND e.seq<=$2 AND e.project_id=ANY($4::text[]) AND classes.projections IS NOT NULL
       AND ('history'=ANY(classes.projections) OR e.visibility='project'
          OR ('needs_you'=ANY(classes.projections) AND e.entity_kind IN
              ('delivery','message','attachment','object','review','review_request','manifest','finding'))
          OR (e.visibility='owner' AND (e.project_id=ANY($7::text[]) AND e.entity_kind IN ('task','ticket','attachment','object','attempt','review','review_request','manifest','finding','relation')
             OR e.project_id=ANY($8::text[]) AND e.entity_kind IN ('request','human_request','media_round','media_item')))
          OR (e.project_id=ANY($9::text[]) AND e.entity_kind IN ('delivery','message')
          AND EXISTS (SELECT FROM checklist.agents_received_rows received
             WHERE received.project_id=e.project_id AND received.visible
               AND (received.message_id=e.entity_id OR received.sort_id='d:'||e.entity_id))))
     ORDER BY e.seq LIMIT $3"
);

const MEDIA_CHANGES: &str = "SELECT e.seq,e.project_id::text AS project_id,classes.projections,NULL::text AS ticket_id,NULL::bigint AS entity_revision
     FROM checklist.events e CROSS JOIN LATERAL (
       SELECT array_agg(name ORDER BY ordinal) AS projections FROM (VALUES
         (7,'needs_you',e.project_id=ANY($5::text[]) AND e.entity_kind='media_review_type'),
         (11,'media',e.project_id=ANY($6::text[]) AND e.entity_kind IN ('media_round','media_item','media_review_type','media_review_context','media_intake'))
       ) AS candidate(ordinal,name,allowed) WHERE allowed
     ) classes
     WHERE e.occurred_at>=$7::timestamptz AND e.occurred_at<=$8::timestamptz
       AND e.seq>$1 AND e.seq<=$2 AND e.project_id=ANY($4::text[]) AND classes.projections IS NOT NULL
       AND e.visibility IN ('project','owner')
     ORDER BY e.seq LIMIT $3";
