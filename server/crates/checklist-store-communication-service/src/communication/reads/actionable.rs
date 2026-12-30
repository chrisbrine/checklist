//! Actionable, deduplicated, filterable `session_inbox` projection (CL-646).

mod query;

use self::query::{
    ActionRow, COUNT_BOUND, Filters, cursor_binding, fetch_rows, open_after_order, resolve_filters,
};
use super::{
    generation_guard::{apply_actionable_guidance, prepare_actionable_page, sanitize_item},
    inbox_cursor::{InboxQuery, InboxView},
    inbox_page::Scope,
    pointer::attach_delivery_pointer,
    resume_guidance::{GuidanceFilter, ProjectAccess, ResumeGuidance, load_access, load_guidance},
    *,
};
use checklist_domain::communication::inbox_projection::{actionable_envelope, build_inbox_item};
use std::collections::BTreeMap;

pub(super) struct ActionableInput<'a> {
    pub(super) query: &'a InboxQuery<'a>,
    pub(super) explicit_project: Option<&'a str>,
    pub(super) key: &'a [u8],
    pub(super) native_recovery: Vec<Value>,
    pub(super) carry_deferred: bool,
    pub(super) budget: InboxBudget,
}

pub(super) async fn read_actionable(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    mut input: ActionableInput<'_>,
) -> Result<Box<RawValue>, ReadError> {
    let filters = resolve_filters(db, input.explicit_project, input.query).await?;
    let (incarnation, now, binding) = cursor_binding(db, scope, &input, &filters).await?;
    let after = open_after_order(input.query, &binding, now, input.key)?;
    let (rows, skipped, hit_bound, last_scanned) =
        fetch_rows(db, scope, input.query, &filters, after).await?;
    let access = load_access(db, scope).await?;
    let guidance = load_view_guidance(db, scope, &access, &input, &filters).await?;
    let grouped = group_messages(db, rows, scope, &access, (incarnation, now, input.key)).await?;
    let payload = build_actionable_payload(
        grouped,
        (&filters, input.query.action_types.as_deref()),
        (scope.caller.generation, &access, guidance),
        (skipped, hit_bound, after, last_scanned),
        (
            &binding,
            now,
            input.key,
            input.native_recovery,
            input.carry_deferred,
        ),
    )?;
    let text = serde_json::to_string(&payload).map_err(|_| Error::Conflict)?;
    input.budget.charge(&text)?;
    RawValue::from_string(text).map_err(|_| Error::Conflict.into())
}

fn build_actionable_payload(
    grouped: Vec<(Value, Vec<String>, i64)>,
    (filters, action_types): (&Filters, Option<&[String]>),
    (caller_gen, access, guidance): (i64, &ProjectAccess, ResumeGuidance),
    (skipped, hit_bound, after, last_scanned): (i64, bool, i64, i64),
    (binding, now, key, native_recovery, carry_deferred): (&str, i64, &[u8], Vec<Value>, bool),
) -> Result<Value, ReadError> {
    let page = prepare_actionable_page(
        grouped,
        (filters.view, action_types, filters.limit),
        (
            caller_gen,
            &access.ack_projects,
            guidance.resumable_stale_count,
        ),
        (hit_bound, COUNT_BOUND, after, last_scanned),
    );
    let next_cursor = page
        .has_more
        .then(|| checklist_store_core::cursors::seal_page(page.watermark, binding, now, key))
        .transpose()?;
    let since_cursor = checklist_store_core::cursors::seal_page(page.watermark, binding, now, key)?;
    let recovery = if native_recovery.is_empty() {
        guidance.recovery_entries
    } else {
        native_recovery
    };
    let mut payload = actionable_envelope(
        page.items,
        filters.view,
        page.counts,
        (skipped, page.has_more, next_cursor, since_cursor),
        (recovery, carry_deferred),
    );
    apply_actionable_guidance(
        &mut payload,
        filters.view == InboxView::Actionable,
        guidance.next_actions,
    );
    Ok(payload)
}

async fn load_view_guidance(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    access: &ProjectAccess,
    input: &ActionableInput<'_>,
    filters: &Filters,
) -> Result<ResumeGuidance, ReadError> {
    if filters.view != InboxView::Actionable {
        return Ok(ResumeGuidance::default());
    }
    load_guidance(
        db,
        scope,
        access,
        GuidanceFilter {
            task_id: filters.task_id.as_deref(),
            triage_id: filters.triage_id.as_deref(),
            attempt_id: input.query.attempt,
            include_native_recovery: input.native_recovery.is_empty(),
        },
    )
    .await
}

async fn group_messages(
    db: &mut PgConnection,
    rows: Vec<ActionRow>,
    scope: &Scope<'_>,
    access: &ProjectAccess,
    (incarnation, now, key): (Uuid, i64, &[u8]),
) -> Result<Vec<(Value, Vec<String>, i64)>, ReadError> {
    let (order_keys, mut by_msg) = collect_by_message(rows, scope, (incarnation, now, key))?;
    let roles = ReplyRoles::load(
        db,
        scope.caller.id.as_str(),
        scope.caller.generation,
        by_msg
            .iter()
            .map(|((p, m), (msg, _, _))| (p.as_str(), m.as_str(), &msg["expected_response"])),
    )
    .await?;
    Ok(order_keys
        .into_iter()
        .filter_map(|pair| {
            let (msg, dels, ord) = by_msg.remove(&pair)?;
            let (mut item, mut reasons) = build_inbox_item(
                &pair.0,
                &pair.1,
                msg,
                dels,
                scope.caller.id.as_str(),
                roles.get(&pair.0, &pair.1),
            );
            sanitize_item(
                &mut item,
                &mut reasons,
                scope.caller.generation,
                Some(&access.ack_projects),
            );
            Some((item, reasons, ord))
        })
        .collect())
}

type MessageMap = BTreeMap<(String, String), (Value, Vec<Value>, i64)>;

fn collect_by_message(
    rows: Vec<ActionRow>,
    scope: &Scope<'_>,
    (incarnation, now, key): (Uuid, i64, &[u8]),
) -> Result<(Vec<(String, String)>, MessageMap), ReadError> {
    let mut order_keys = Vec::new();
    let mut by_msg: MessageMap = BTreeMap::new();
    for row in rows {
        let (Some(mut del), Some(msg)) = (row.delivery, row.message) else {
            continue;
        };
        let pair = (row.project_id.clone(), row.message_id.clone());
        attach_delivery_pointer(
            &mut del,
            &msg["subject"],
            (&row.project_id, &row.delivery_id, &row.message_id),
            (incarnation, now, scope, key),
        );
        if let Some(entry) = by_msg.get_mut(&pair) {
            push_unique_delivery(&mut entry.1, del);
            entry.2 = entry.2.min(row.storage_order);
        } else {
            let raw = raw_message(msg, row.content_source.as_deref())?;
            let parsed: Value = serde_json::from_str(raw.get()).map_err(|_| Error::Conflict)?;
            order_keys.push(pair.clone());
            by_msg.insert(pair, (parsed, vec![del], row.storage_order));
        }
    }
    Ok((order_keys, by_msg))
}

fn push_unique_delivery(deliveries: &mut Vec<Value>, del: Value) {
    if !deliveries.iter().any(|e| e["id"] == del["id"]) {
        deliveries.push(del);
    }
}
