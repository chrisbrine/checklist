use crate::{MediaScope, build_media_task, header::HeaderCoreRow};
use checklist_domain::protocol::dto::{MediaResult, MediaTask};
use checklist_store_activity::Cursor;
use checklist_store_core::Error;
use checklist_store_media_decisions::decision_result_changed;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

#[derive(sqlx::FromRow)]
struct UnsentRow {
    kind: String,
    item_id: String,
    task_id: Option<String>,
    basis: Option<String>,
    decision_body: Value,
}

#[derive(sqlx::FromRow)]
struct DestTicketRow {
    pos: i64,
    total_visible: i64,
    id: Option<String>,
    key: Option<String>,
    title: Option<String>,
    status_name: Option<String>,
}

pub(crate) async fn load_unsent(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    round_id: &str,
    core: &HeaderCoreRow,
) -> Result<(u64, u64), Error> {
    let (sent_ids, sent_tasks) =
        extract_sent_decisions(&core.round_body, core.round_task_id.as_deref());
    let rows: Vec<UnsentRow> = sqlx::query_as(concat!(
        include_str!("sql/header_result_unsent.sql"),
        include_str!("sql/manifest_members_header.sql"),
        include_str!("sql/header_result_unsent_tail.sql"),
    ))
    .bind(scope.project)
    .bind(round_id)
    .bind(&sent_ids)
    .bind(&sent_tasks)
    .bind(scope.can_read_tickets)
    .fetch_all(&mut *db)
    .await?;
    Ok(compute_unsent(rows, core.visible_round_task_id()))
}

fn extract_sent_decisions(
    round_body: &Value,
    round_task_id: Option<&str>,
) -> (Vec<String>, Vec<String>) {
    let receipt = &round_body["last_result_sent"];
    let mut ids = Vec::new();
    let mut tasks = Vec::new();
    if let Some(sends) = receipt["sends"].as_array() {
        for (task, list) in sends
            .iter()
            .filter_map(|s| Some((s["task_id"].as_str()?, &s["decision_ids"])))
        {
            push_decision_ids(list, task, &mut ids, &mut tasks);
        }
    } else if let Some(task) = round_task_id {
        push_decision_ids(&receipt["decision_ids"], task, &mut ids, &mut tasks);
    }
    (ids, tasks)
}

fn push_decision_ids(list: &Value, task: &str, ids: &mut Vec<String>, tasks: &mut Vec<String>) {
    for id in list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        ids.push(id.to_owned());
        tasks.push(task.to_owned());
    }
}

fn compute_unsent(rows: Vec<UnsentRow>, fallback: Option<&str>) -> (u64, u64) {
    let mut baseline: BTreeMap<String, (String, Value)> = BTreeMap::new();
    let mut members = Vec::new();
    for row in rows {
        match (row.kind.as_str(), row.task_id) {
            ("baseline", Some(task)) => {
                baseline.insert(row.item_id, (task, row.decision_body));
            }
            ("baseline", None) => {}
            (_, task_id) => members.push(UnsentRow { task_id, ..row }),
        }
    }
    let mut counts = (0u64, 0u64);
    for member in members {
        let (du, dw) = classify_member(&member, fallback, &mut baseline);
        counts.0 += du;
        counts.1 += dw;
    }
    counts
}

fn classify_member(
    member: &UnsentRow,
    fallback: Option<&str>,
    baseline: &mut BTreeMap<String, (String, Value)>,
) -> (u64, u64) {
    let Some(basis) = member.basis.as_deref() else {
        return (0, 0);
    };
    if member.decision_body["review_basis_signature"].as_str() != Some(basis) {
        return (0, 0);
    }
    let disp = member.decision_body["disposition"].as_str();
    if disp == Some("withdrawn") {
        return (u64::from(baseline.remove(&member.item_id).is_some()), 0);
    }
    if !matches!(
        disp,
        Some("accepted" | "excluded" | "changes_requested" | "needs_look")
    ) {
        return (0, 0);
    }
    let Some(dest) = member.task_id.as_deref().or(fallback) else {
        return (0, 1);
    };
    let changed = baseline
        .get(&member.item_id)
        .is_none_or(|(old_task, old_dec)| {
            old_task != dest || decision_result_changed(old_dec, &member.decision_body)
        });
    (u64::from(changed), 0)
}

pub(crate) async fn load_result(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    core: &HeaderCoreRow,
    cursor: &Cursor<'_>,
    offset: usize,
    (unsent, without_ticket): (u64, u64),
) -> Result<MediaResult, Error> {
    let receipt = &core.round_body["last_result_sent"];
    let sent_at = receipt["at"].as_str().map(str::to_owned);
    let raw_dests = extract_destinations(receipt, core.round_task_id.as_deref());
    if offset > 0 && offset > raw_dests.len() {
        return Err(Error::CursorReset);
    }
    if sent_at.is_none() || !scope.can_read_tickets || raw_dests.is_empty() {
        return Ok(MediaResult {
            sent_at,
            ticket_count: "0".into(),
            tickets: Vec::new(),
            more_tickets: None,
            unsent: unsent.to_string(),
            without_ticket: without_ticket.to_string(),
        });
    }
    let (total_visible, tickets, more_tickets) =
        load_visible_dest_tickets(db, scope.project, &raw_dests, cursor, offset).await?;
    Ok(MediaResult {
        sent_at,
        ticket_count: total_visible.to_string(),
        tickets,
        more_tickets,
        unsent: unsent.to_string(),
        without_ticket: without_ticket.to_string(),
    })
}

async fn load_visible_dest_tickets(
    db: &mut PgConnection,
    project: &str,
    raw_dests: &[String],
    cursor: &Cursor<'_>,
    offset: usize,
) -> Result<(i64, Vec<MediaTask>, Option<String>), Error> {
    let rows: Vec<DestTicketRow> = sqlx::query_as(include_str!("sql/header_result_tickets.sql"))
        .bind(project)
        .bind(raw_dests)
        .bind(offset as i64)
        .fetch_all(&mut *db)
        .await?;
    let total_visible = rows.first().map_or(0, |r| r.total_visible);
    let valid_rows: Vec<_> = rows.into_iter().filter(|r| r.id.is_some()).collect();
    if offset > 0 && valid_rows.is_empty() {
        return Err(Error::CursorReset);
    }
    let has_more = valid_rows.len() > 50;
    let page: Vec<_> = valid_rows.into_iter().take(50).collect();
    let last_pos = page.last().map(|r| r.pos);
    let tickets: Vec<MediaTask> = page
        .into_iter()
        .filter_map(|r| build_media_task(r.id, r.key, r.title, r.status_name))
        .collect();
    let more_tickets = (has_more && !tickets.is_empty())
        .then(|| cursor.seal_stable(last_pos.ok_or(Error::Conflict)?))
        .transpose()?;
    Ok((total_visible, tickets, more_tickets))
}

fn extract_destinations(receipt: &Value, round_task_id: Option<&str>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    if let Some(sends) = receipt["sends"].as_array() {
        return sends
            .iter()
            .filter_map(|s| s["task_id"].as_str())
            .filter(|id| seen.insert((*id).to_owned()))
            .map(str::to_owned)
            .collect();
    }
    receipt
        .is_object()
        .then_some(round_task_id)
        .flatten()
        .map(str::to_owned)
        .into_iter()
        .collect()
}
