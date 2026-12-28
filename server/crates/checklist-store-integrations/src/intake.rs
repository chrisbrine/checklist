//! Atomic Draft ticket + `external_items` intake transaction (§2.1 #3, §4.2, §4.5, §5).

mod lazy;
mod persist;
mod taxonomy;

use checklist_integration_core::{
    BugStarterFields, ExternalItemCounts, ExternalVisibility, IntegrationRefusalCode,
    NormalizedExternalState, TicketKind, TicketPriority,
};
use checklist_store_core::{Lane, Primary};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_projects::Actor;
use checklist_store_triage::{add_new_task, lock_project};
use serde_json::json;
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::codec::{deterministic_intake_command_id, require_non_empty};
use crate::error::IntegrationStoreError;
use crate::items::{allocate_regression_generation, lookup_latest_external_item};
use crate::links::get_link;
use crate::types::{ExternalItemDisposition, ExternalItemIdentity, ExternalItemRecord, LinkState};
use persist::{create_draft_ticket, insert_imported_item, upgrade_skipped_item};

/// Input for atomically creating a Draft ticket and its `external_items` record.
#[derive(Clone, Debug)]
pub struct AtomicIntakeInput {
    pub link_id: String,
    pub store_incarnation: Uuid,
    pub default_triage_name: String,
    pub external_id: String,
    pub external_key: String,
    pub short_ref: String,
    pub url: String,
    pub title: String,
    pub brief: String,
    pub kind: TicketKind,
    pub priority: TicketPriority,
    pub starter_fields: BugStarterFields,
    pub extra_tag_ids: Vec<String>,
    pub related_task_ids: Vec<String>,
    pub normalized_state: NormalizedExternalState,
    pub state_label: String,
    pub visibility: ExternalVisibility,
    pub counts: Option<ExternalItemCounts>,
    pub last_external_updated_at: Option<OffsetDateTime>,
    pub observed_at: OffsetDateTime,
    pub content_sha256: [u8; 32],
    pub snapshot_attachment_id: Option<String>,
    pub regression_of_resolved: bool,
}

/// Outcome of an atomic intake call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IntakeOutcome {
    Created {
        command_id: Uuid,
        task_id: String,
        task_key: String,
        epic_id: String,
        triage_id: String,
        item: ExternalItemRecord,
    },
    AlreadyImported(ExternalItemRecord),
    BlockedTombstone(ExternalItemRecord),
    AlreadySkipped(ExternalItemRecord),
}

/// Result returned by `import_item_in_tx` before the caller flushes `events` and commits.
pub struct IntakeTxResult {
    pub outcome: IntakeOutcome,
    pub events: Vec<EventDraft>,
}

enum IntakeDisposition {
    ShortCircuit(Box<IntakeOutcome>),
    InsertNew {
        generation: i32,
        regression_task_id: Option<String>,
    },
    UpgradeSkippedClosed {
        item_id: String,
        generation: i32,
    },
}

/// Open a verified-primary write transaction on `primary`, execute atomic intake,
/// and commit domain records + events together.
pub async fn import_item_atomic(
    primary: &Primary,
    input: &AtomicIntakeInput,
) -> Result<IntakeOutcome, IntegrationStoreError> {
    let (mut tx, _) = primary.begin(Lane::Write).await?;
    let result = import_item_in_tx(&mut tx, input).await?;
    finish_transaction(tx, result.events, false).await?;
    Ok(result.outcome)
}

/// Acquire the canonical intake lock order (`epic_reference_fence FOR SHARE`,
/// `project_work_fences FOR UPDATE`, then `lock_record_order`) before any insert
/// into `storage_order`-bearing tables such as `checklist.tags`.
pub async fn lock_intake_order(
    db: &mut PgConnection,
    project_id: &str,
) -> Result<(), IntegrationStoreError> {
    lock_project(db, project_id).await?;
    checklist_store_core::lock_record_order(db).await?;
    Ok(())
}

/// Execute atomic Draft ticket creation, lazy Epic/Triage/tag resolution, `external_items`
/// persistence, and deterministic UUIDv5 command recording inside the caller's transaction.
pub async fn import_item_in_tx(
    db: &mut PgConnection,
    input: &AtomicIntakeInput,
) -> Result<IntakeTxResult, IntegrationStoreError> {
    require_non_empty(&input.external_id, "external_id", 512)?;
    require_non_empty(&input.title, "title", 2000)?;
    let link = load_active_link(db, &input.link_id).await?;
    lock_intake_order(db, &link.project_id).await?;

    let latest = lookup_latest_external_item(
        db,
        &link.provider_id,
        &link.host,
        &link.external_scope,
        &input.external_id,
    )
    .await?;
    let (generation, upgrade_id, regression_task) =
        match classify_existing(db, latest, input.regression_of_resolved).await? {
            IntakeDisposition::ShortCircuit(outcome) => {
                return Ok(IntakeTxResult {
                    outcome: *outcome,
                    events: Vec::new(),
                });
            }
            IntakeDisposition::InsertNew {
                generation,
                regression_task_id,
            } => (generation, None, regression_task_id),
            IntakeDisposition::UpgradeSkippedClosed {
                item_id,
                generation,
            } => (generation, Some(item_id), None),
        };
    materialize_intake(db, &link, input, (generation, upgrade_id, regression_task)).await
}

async fn load_active_link(
    db: &mut PgConnection,
    link_id: &str,
) -> Result<crate::types::IntegrationLinkRecord, IntegrationStoreError> {
    let link = get_link(db, link_id).await?;
    if link.removed_at.is_some() {
        return Err(IntegrationStoreError::NotFound);
    }
    if link.state == LinkState::PausedRestore {
        return Err(IntegrationStoreError::refusal(
            IntegrationRefusalCode::IntegrationLinkPausedRestore,
            "link is paused after restore until owner confirmation",
        ));
    }
    if link.state != LinkState::Active {
        return Err(IntegrationStoreError::conflict(
            "link has no active account",
        ));
    }
    Ok(link)
}

async fn resolve_intake_targets(
    db: &mut PgConnection,
    link: &crate::types::IntegrationLinkRecord,
    triage_name: &str,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<(String, String, String), IntegrationStoreError> {
    let epic_id = lazy::resolve_epic(db, link, triage_name, actor, events).await?;
    let triage_id = lazy::resolve_plan_triage(db, link, triage_name, actor, events).await?;
    let source_tag =
        taxonomy::resolve_source_tag(db, &link.project_id, &link.provider_id, actor, events)
            .await?;
    Ok((epic_id, triage_id, source_tag))
}

async fn materialize_intake(
    db: &mut PgConnection,
    link: &crate::types::IntegrationLinkRecord,
    input: &AtomicIntakeInput,
    plan: (i32, Option<String>, Option<String>),
) -> Result<IntakeTxResult, IntegrationStoreError> {
    let (generation, upgrade_id, regression_task) = plan;
    let identity = link_item_identity(link, &input.external_id, generation);
    let command_id = deterministic_intake_command_id(input.store_incarnation, &identity);
    let actor = intake_actor(&link.provider_id, command_id);
    let mut events = Vec::new();
    let (epic_id, triage_id, source_tag) =
        resolve_intake_targets(db, link, &input.default_triage_name, &actor, &mut events).await?;
    let (task_id, task_key) = create_draft_ticket(
        db,
        &link.project_id,
        (&epic_id, &source_tag, regression_task.as_deref()),
        input,
        &actor,
        &mut events,
    )
    .await?;
    add_new_task(
        db,
        &link.project_id,
        &actor,
        &mut events,
        (&json!(triage_id), None),
        &task_id,
    )
    .await?;
    let item = match upgrade_id {
        Some(item_id) => upgrade_skipped_item(db, &item_id, &task_id, input).await?,
        None => {
            insert_imported_item(db, &link.project_id, &link.id, &task_id, &identity, input).await?
        }
    };
    persist::record_intake_command(
        db,
        &actor.principal,
        command_id,
        &link.project_id,
        input.store_incarnation,
        (&task_id, &item.id),
    )
    .await?;
    Ok(IntakeTxResult {
        outcome: IntakeOutcome::Created {
            command_id,
            task_id,
            task_key,
            epic_id,
            triage_id,
            item,
        },
        events,
    })
}

fn link_item_identity(
    link: &crate::types::IntegrationLinkRecord,
    external_id: &str,
    regression_generation: i32,
) -> ExternalItemIdentity {
    ExternalItemIdentity {
        provider_id: link.provider_id.clone(),
        host: link.host.clone(),
        external_scope: link.external_scope.clone(),
        external_id: external_id.to_owned(),
        regression_generation,
    }
}

async fn classify_existing(
    db: &mut PgConnection,
    latest: Option<ExternalItemRecord>,
    regression_of_resolved: bool,
) -> Result<IntakeDisposition, IntegrationStoreError> {
    let Some(existing) = latest else {
        return Ok(IntakeDisposition::InsertNew {
            generation: 0,
            regression_task_id: None,
        });
    };
    match existing.disposition {
        ExternalItemDisposition::TombstonePurged => Ok(IntakeDisposition::ShortCircuit(Box::new(
            IntakeOutcome::BlockedTombstone(existing),
        ))),
        ExternalItemDisposition::SkippedOnlyNew | ExternalItemDisposition::Unlinked => Ok(
            IntakeDisposition::ShortCircuit(Box::new(IntakeOutcome::AlreadySkipped(existing))),
        ),
        ExternalItemDisposition::SkippedClosed => Ok(IntakeDisposition::UpgradeSkippedClosed {
            item_id: existing.id,
            generation: existing.identity.regression_generation,
        }),
        ExternalItemDisposition::Imported | ExternalItemDisposition::Linked => {
            if regression_of_resolved && existing.checklist_resolved_at.is_some() {
                let (next_gen, prior_task) =
                    allocate_regression_generation(db, &existing.id).await?;
                Ok(IntakeDisposition::InsertNew {
                    generation: next_gen,
                    regression_task_id: prior_task,
                })
            } else {
                Ok(IntakeDisposition::ShortCircuit(Box::new(
                    IntakeOutcome::AlreadyImported(existing),
                )))
            }
        }
        ExternalItemDisposition::ResolvedThenRegressed => Ok(IntakeDisposition::InsertNew {
            generation: existing.identity.regression_generation + 1,
            regression_task_id: existing.task_id,
        }),
    }
}

fn intake_actor(provider_id: &str, command_id: Uuid) -> Actor {
    let principal = format!("service:integration-{provider_id}");
    Actor {
        principal: principal.clone(),
        issuer: principal,
        generation: 0,
        key_version: 0,
        proof: None,
        command_id: command_id.to_string(),
    }
}
