//! Ticket creation and `external_items` persistence helpers for atomic intake.

use checklist_domain::identity::Digest;
use checklist_integration_core::{BugStarterFields, TicketKind};
use checklist_store_events::EventDraft;
use checklist_store_projects::{Actor, Fault};
use checklist_store_tickets::mutations::{self, Effects, TriageMembershipChange};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::pin::Pin;
use uuid::Uuid;

use crate::error::IntegrationStoreError;
use crate::intake::AtomicIntakeInput;
use crate::items::{
    ExternalItemRow, bind_observation_fields, build_insert_item, decode_item_row,
    encode_observation, insert_external_item, item_columns,
};
use crate::types::{ExternalItemDisposition, ExternalItemIdentity, ExternalItemRecord};

pub(super) async fn create_draft_ticket(
    db: &mut PgConnection,
    project_id: &str,
    wiring: (&str, &str, Option<&str>),
    input: &AtomicIntakeInput,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<(String, String), IntegrationStoreError> {
    let args = build_draft_ticket_args(wiring, input);
    let mut effects = create_only_effects(actor, events);
    let created = mutations::write(db, project_id, "task_create", &args, &mut effects).await?;
    let task_id = created["id"]
        .as_str()
        .ok_or_else(|| IntegrationStoreError::conflict("task_create returned no id"))?
        .to_owned();
    let task_key = created["key"]
        .as_str()
        .ok_or_else(|| IntegrationStoreError::conflict("task_create returned no key"))?
        .to_owned();
    sqlx::query(
        "UPDATE checklist.tickets
         SET details = jsonb_set(details, '{origin}', '\"integration_import\"'::jsonb)
         WHERE project_id = $1 AND id = $2",
    )
    .bind(project_id)
    .bind(&task_id)
    .execute(db)
    .await?;
    Ok((task_id, task_key))
}

fn build_draft_ticket_args(wiring: (&str, &str, Option<&str>), input: &AtomicIntakeInput) -> Value {
    let (epic_id, source_tag, regression_task) = wiring;
    let mut tags = vec![source_tag.to_owned()];
    for tag in &input.extra_tag_ids {
        if !tags.contains(tag) {
            tags.push(tag.clone());
        }
    }
    let mut links = Vec::new();
    for target in regression_task
        .into_iter()
        .chain(input.related_task_ids.iter().map(String::as_str))
    {
        if !links.iter().any(|l: &Value| l["target_task_id"] == target) {
            links.push(json!({
                "target_task_id": target,
                "relation": "related_to",
                "required": false,
            }));
        }
    }
    let mut args = json!({
        "title": input.title,
        "brief": input.brief,
        "readiness": "draft",
        "kind": input.kind.as_str(),
        "priority": input.priority.as_str(),
        "epic_id": epic_id,
        "tag_ids": tags,
        "links": links,
    });
    if let Some(starter) = starter_fields_json(input.kind, &input.starter_fields) {
        args["starter_fields"] = starter;
    }
    args
}

fn starter_fields_json(kind: TicketKind, fields: &BugStarterFields) -> Option<Value> {
    let pairs: &[(&str, &Option<String>)] = match kind {
        TicketKind::Bug => &[
            ("reproduction", &fields.reproduction),
            ("expected", &fields.expected),
            ("actual", &fields.actual),
        ],
        TicketKind::Playtest => &[("platform", &fields.platform), ("build", &fields.build)],
        _ => &[],
    };
    let mut map = serde_json::Map::new();
    for (k, v) in pairs {
        if let Some(val) = v.as_deref().filter(|s| !s.trim().is_empty()) {
            map.insert((*k).to_owned(), json!(val));
        }
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

pub(super) async fn insert_imported_item(
    db: &mut PgConnection,
    project_id: &str,
    link_id: &str,
    task_id: &str,
    identity: &ExternalItemIdentity,
    input: &AtomicIntakeInput,
) -> Result<ExternalItemRecord, IntegrationStoreError> {
    let place = (
        project_id,
        Some(link_id),
        Some(task_id),
        "imported",
        ExternalItemDisposition::Imported,
        input.snapshot_attachment_id.as_deref(),
    );
    let params = build_insert_item!(input, identity, place);
    let row = insert_external_item(db, &params).await??;
    decode_item_row(row)
}

pub(super) async fn upgrade_skipped_item(
    db: &mut PgConnection,
    item_id: &str,
    task_id: &str,
    input: &AtomicIntakeInput,
) -> Result<ExternalItemRecord, IntegrationStoreError> {
    let query = sqlx::query_as::<_, ExternalItemRow>(concat!(
        "UPDATE checklist.external_items
         SET task_id = $2, disposition = 'imported', normalized_state = $3,
             state_label = $4, visibility = $5, counts = $6,
             last_external_updated_at = COALESCE($7, last_external_updated_at),
             observed_at = $8, content_sha256 = $9,
             snapshot_attachment_id = COALESCE($10, snapshot_attachment_id),
             last_error_code = NULL, updated_at = clock_timestamp()
         WHERE id = $1 AND disposition = 'skipped_closed'
         RETURNING ",
        item_columns!()
    ))
    .bind(item_id)
    .bind(task_id);
    let row = bind_observation_fields(query, encode_observation!(input))
        .bind(input.snapshot_attachment_id.as_deref())
        .fetch_one(db)
        .await?;
    decode_item_row(row)
}

fn create_only_effects<'a>(actor: &'a Actor, events: &'a mut Vec<EventDraft>) -> Effects<'a> {
    fn noop_terminal<'db>(
        _: &'db mut PgConnection,
        _: &'db str,
        _: &'db str,
        _: &'db Actor,
        _: &'db mut Vec<EventDraft>,
    ) -> Pin<Box<dyn Future<Output = Result<(), Fault>> + Send + 'db>> {
        Box::pin(async { Ok(()) })
    }
    fn noop_triage<'db>(
        _: &'db mut PgConnection,
        _: &'db str,
        _: &'db Value,
        _: TriageMembershipChange<'db>,
        _: &'db Actor,
        _: &'db mut Vec<EventDraft>,
    ) -> Pin<Box<dyn Future<Output = Result<(), Fault>> + Send + 'db>> {
        Box::pin(async { Ok(()) })
    }
    Effects {
        actor,
        events,
        terminal: noop_terminal,
        triage_membership: noop_triage,
    }
}

pub(super) async fn record_intake_command(
    db: &mut PgConnection,
    cmd: (&str, Uuid),
    scope: (&str, Uuid),
    created: (&str, &str),
) -> Result<(), IntegrationStoreError> {
    let ((principal, command_id), (project_id, incarnation), (task_id, item_id)) =
        (cmd, scope, created);
    let digest = Digest::hash(command_id.as_bytes());
    sqlx::query(
        "INSERT INTO checklist.commands (
             principal, command_id, project_id, method, digest, incarnation,
             admitted_at, terminal_at, replay_until, state, result, receipt_kind, semantic_committed
         ) VALUES (
             $1, $2, $3, 'integration_intake', $4, $5,
             clock_timestamp(), clock_timestamp(), clock_timestamp() + interval '30 days',
             'succeeded', $6, 'command', true
         ) ON CONFLICT (principal, command_id) DO NOTHING",
    )
    .bind(principal)
    .bind(command_id.to_string())
    .bind(project_id)
    .bind(digest.as_bytes())
    .bind(incarnation)
    .bind(json!({"task_id": task_id, "external_item_id": item_id}))
    .execute(db)
    .await?;
    Ok(())
}
