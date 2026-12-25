//! Reference oracle and 21-kind negative mutation harness for CL-888.
//! Lives purely in `checklist-difftest` (zero test-only production code).

use super::identity_fixture::PROJECT;
pub(crate) use super::oracle_observe::observe_footprint;
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum RefKind {
    InlineString,
    InlineObjectKey,
    InlineUnicodeEscape,
    InlineSubstringNonMatch,
    DetachedString,
    DetachedObjectKey,
    DetachedCorruptFailClosed,
    ScopeOperationError,
    ScopeImportPreview,
    ScopeLargeReceipt,
    ProtectedReceipt,
    LateConcurrentWrite,
    OperationIntent,
    QuerySnapshot,
    EpicStructuralShared,
    StorageJobTokens,
    CleanupPreviewRefs,
    OversizedUnprovenSource,
    ObjectHolds,
    EventHistory,
    SafetyAndUnsettledWork,
}

impl RefKind {
    pub(crate) const ALL: [Self; 21] = [
        Self::InlineString,
        Self::InlineObjectKey,
        Self::InlineUnicodeEscape,
        Self::InlineSubstringNonMatch,
        Self::DetachedString,
        Self::DetachedObjectKey,
        Self::DetachedCorruptFailClosed,
        Self::ScopeOperationError,
        Self::ScopeImportPreview,
        Self::ScopeLargeReceipt,
        Self::ProtectedReceipt,
        Self::LateConcurrentWrite,
        Self::OperationIntent,
        Self::QuerySnapshot,
        Self::EpicStructuralShared,
        Self::StorageJobTokens,
        Self::CleanupPreviewRefs,
        Self::OversizedUnprovenSource,
        Self::ObjectHolds,
        Self::EventHistory,
        Self::SafetyAndUnsettledWork,
    ];
}

const COMMAND_DROP_PREFIXES: &[(RefKind, &str)] = &[
    (RefKind::InlineString, "cmd-inline-str-"),
    (RefKind::InlineObjectKey, "cmd-inline-key-"),
    (RefKind::InlineUnicodeEscape, "cmd-inline-uni-"),
    (RefKind::DetachedString, "cmd-det-str-"),
    (RefKind::DetachedObjectKey, "cmd-det-key-"),
    (RefKind::DetachedCorruptFailClosed, "cmd-det-corrupt-"),
    (RefKind::ScopeOperationError, "cmd-scope-operr-"),
    (RefKind::ScopeImportPreview, "cmd-scope-imp-"),
    (RefKind::ScopeLargeReceipt, "cmd-scope-large-"),
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SweepFootprint {
    pub(crate) purged_tickets: BTreeSet<String>,
    pub(crate) retained_reasons: BTreeMap<String, String>,
    pub(crate) expired_commands: BTreeSet<String>,
    pub(crate) cleared_operations: BTreeSet<Uuid>,
    pub(crate) deleted_snapshots: BTreeSet<Uuid>,
    pub(crate) removed_notes: BTreeSet<String>,
    pub(crate) retained_notes: BTreeSet<String>,
    pub(crate) scrubbed_events: BTreeSet<i64>,
    pub(crate) object_reasons: BTreeMap<Uuid, Option<String>>,
    pub(crate) late_receipt_expired: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct OracleTicketSpec {
    pub(crate) task_id: String,
    pub(crate) notes: Vec<String>,
    pub(crate) shared_by_epic: Vec<String>,
    pub(crate) shared_by_job: Vec<String>,
    pub(crate) shared_by_preview: Vec<String>,
    pub(crate) shared_by_large: Vec<String>,
    pub(crate) safety_reason: Option<String>,
    pub(crate) objects: Vec<(Uuid, Option<String>)>,
}

impl OracleTicketSpec {
    pub(crate) fn simple(task_id: &str, notes: Vec<String>, safety_reason: Option<&str>) -> Self {
        Self {
            task_id: task_id.into(),
            notes,
            shared_by_epic: Vec::new(),
            shared_by_job: Vec::new(),
            shared_by_preview: Vec::new(),
            shared_by_large: Vec::new(),
            safety_reason: safety_reason.map(str::to_owned),
            objects: Vec::new(),
        }
    }
}

/// Exact single-statement reference oracle for `checklist.commands` matching
/// `receipts_match.sql` verbatim against every terminal row in the store.
pub(crate) async fn exact_command_matches(
    pool: &PgPool,
    project: &str,
    keys: &[String],
) -> Vec<(String, bool)> {
    const ORACLE_SQL: &str = concat!(
        "WITH candidates AS (SELECT * FROM checklist.commands WHERE state IN ('succeeded','failed'))\n",
        include_str!("../../../checklist-store-retention/src/retention_records/receipts_match.sql")
    );
    let rows: Vec<(String, String, bool)> = sqlx::query_as(ORACLE_SQL)
        .bind(project)
        .bind(keys)
        .bind(20_001_i64)
        .fetch_all(pool)
        .await
        .unwrap();
    rows.into_iter().map(|(_, id, prot)| (id, prot)).collect()
}

/// Evaluate expected footprint from pre-sweep DB state, optionally omitting one
/// `RefKind` to prove in the negative test that every single reference kind is
/// load-bearing and caught by equivalence checking.
pub(crate) async fn evaluate_oracle(
    pool: &PgPool,
    tickets: &[OracleTicketSpec],
    all_snapshots: &[Uuid],
    omitted: Option<RefKind>,
) -> SweepFootprint {
    let mut fp = SweepFootprint {
        purged_tickets: BTreeSet::new(),
        retained_reasons: BTreeMap::new(),
        expired_commands: BTreeSet::new(),
        cleared_operations: BTreeSet::new(),
        deleted_snapshots: BTreeSet::new(),
        removed_notes: BTreeSet::new(),
        retained_notes: BTreeSet::new(),
        scrubbed_events: BTreeSet::new(),
        object_reasons: BTreeMap::new(),
        late_receipt_expired: omitted != Some(RefKind::LateConcurrentWrite),
    };
    for spec in tickets {
        evaluate_ticket_oracle(pool, spec, all_snapshots, omitted, &mut fp).await;
    }
    fp
}

async fn evaluate_ticket_oracle(
    pool: &PgPool,
    spec: &OracleTicketSpec,
    all_snapshots: &[Uuid],
    omitted: Option<RefKind>,
    fp: &mut SweepFootprint,
) {
    if omitted != Some(RefKind::SafetyAndUnsettledWork)
        && let Some(reason) = &spec.safety_reason
    {
        fp.retained_reasons
            .insert(spec.task_id.clone(), reason.clone());
        fp.retained_notes.extend(spec.notes.iter().cloned());
        return;
    }
    let shared = collect_shared_notes(spec, omitted);
    let mut keys: Vec<String> = spec
        .notes
        .iter()
        .filter(|n| !shared.contains(*n))
        .cloned()
        .collect();
    keys.push(spec.task_id.clone());

    let cmd_matches = oracle_commands_with_omission(pool, PROJECT, &keys, omitted).await;
    let prot_cmd =
        omitted != Some(RefKind::ProtectedReceipt) && cmd_matches.iter().any(|(_, p)| *p);
    let (ops, prot_op) = if omitted == Some(RefKind::OperationIntent) {
        (Vec::new(), false)
    } else {
        oracle_operations(pool, &keys).await
    };
    let (snaps, prot_snap) = if omitted == Some(RefKind::QuerySnapshot) {
        (Vec::new(), false)
    } else {
        oracle_snapshots(pool, &keys, all_snapshots).await
    };
    if prot_cmd || prot_op || prot_snap {
        fp.retained_reasons
            .insert(spec.task_id.clone(), "PURGE_RECEIPT_PROTECTED".into());
        fp.retained_notes.extend(spec.notes.iter().cloned());
        return;
    }
    fp.purged_tickets.insert(spec.task_id.clone());
    fp.expired_commands
        .extend(cmd_matches.into_iter().map(|(id, _)| id));
    fp.cleared_operations.extend(ops);
    fp.deleted_snapshots.extend(snaps);
    record_purged_ticket_details(pool, spec, &shared, &keys, omitted, fp).await;
}

async fn record_purged_ticket_details(
    pool: &PgPool,
    spec: &OracleTicketSpec,
    shared: &BTreeSet<String>,
    keys: &[String],
    omitted: Option<RefKind>,
    fp: &mut SweepFootprint,
) {
    for note in &spec.notes {
        if shared.contains(note) {
            fp.retained_notes.insert(note.clone());
        } else {
            fp.removed_notes.insert(note.clone());
        }
    }
    if omitted != Some(RefKind::EventHistory) {
        let evs: Vec<i64> = sqlx::query_scalar(
            "SELECT seq FROM checklist.events WHERE project_id=$1
               AND (entity_id=ANY($2) OR checklist.retention_references(payload,$2))",
        )
        .bind(PROJECT)
        .bind(keys)
        .fetch_all(pool)
        .await
        .unwrap();
        fp.scrubbed_events.extend(evs);
    }
    for (obj, reason) in &spec.objects {
        let effective = (omitted != Some(RefKind::ObjectHolds))
            .then(|| reason.clone())
            .flatten();
        fp.object_reasons.insert(*obj, effective);
    }
}

fn collect_shared_notes(spec: &OracleTicketSpec, omitted: Option<RefKind>) -> BTreeSet<String> {
    let mut shared = BTreeSet::new();
    if omitted != Some(RefKind::EpicStructuralShared) {
        shared.extend(spec.shared_by_epic.iter().cloned());
    }
    if omitted != Some(RefKind::StorageJobTokens) {
        shared.extend(spec.shared_by_job.iter().cloned());
    }
    if omitted != Some(RefKind::CleanupPreviewRefs) {
        shared.extend(spec.shared_by_preview.iter().cloned());
    }
    if omitted != Some(RefKind::OversizedUnprovenSource) {
        shared.extend(spec.shared_by_large.iter().cloned());
    }
    shared
}

async fn oracle_commands_with_omission(
    pool: &PgPool,
    project: &str,
    keys: &[String],
    omitted: Option<RefKind>,
) -> Vec<(String, bool)> {
    let mut matches = exact_command_matches(pool, project, keys).await;
    let Some(kind) = omitted else {
        return matches;
    };
    if kind == RefKind::InlineSubstringNonMatch {
        append_substring_matches(pool, keys, &mut matches).await;
        return matches;
    }
    if let Some((_, prefix)) = COMMAND_DROP_PREFIXES.iter().find(|(k, _)| *k == kind) {
        matches.retain(|(id, _)| !id.starts_with(prefix));
    }
    matches
}

async fn append_substring_matches(
    pool: &PgPool,
    keys: &[String],
    matches: &mut Vec<(String, bool)>,
) {
    let subs: Vec<(String, bool)> = sqlx::query_as(
        "SELECT command_id::text, protected_refcount>0 FROM checklist.commands
         WHERE state IN ('succeeded','failed') AND result IS NOT NULL
           AND EXISTS(SELECT FROM unnest($1::text[]) k WHERE result::text LIKE '%'||k||'%')",
    )
    .bind(keys)
    .fetch_all(pool)
    .await
    .unwrap();
    for row in subs {
        if !matches.iter().any(|(id, _)| id == &row.0) {
            matches.push(row);
        }
    }
}

async fn oracle_operations(pool: &PgPool, keys: &[String]) -> (Vec<Uuid>, bool) {
    let rows: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT op.id,
                op.state IN ('queued','running')
                  AND op.method NOT IN ('task_purge_preview','media_intake_preview','attachment_cleanup_preview')
         FROM checklist.operations op
         WHERE (op.intent IS NOT NULL OR op.intent_payload_id IS NOT NULL)
           AND COALESCE(checklist.retention_references(
                 COALESCE(op.intent, checklist.retention_receipt_payload(op.intent_payload_id)),
                 $1), true)",
    )
    .bind(keys)
    .fetch_all(pool)
    .await
    .unwrap();
    split_protected_ids(rows)
}

async fn oracle_snapshots(pool: &PgPool, keys: &[String], all_snaps: &[Uuid]) -> (Vec<Uuid>, bool) {
    let rows: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT qs.id,
                checklist.retention_receipt_payload(qs.payload_id) IS NULL
         FROM checklist.query_snapshots qs
         WHERE qs.id=ANY($2)
           AND qs.expires_at > statement_timestamp()
           AND COALESCE(checklist.retention_references(
                 checklist.retention_receipt_payload(qs.payload_id), $1), true)",
    )
    .bind(keys)
    .bind(all_snaps)
    .fetch_all(pool)
    .await
    .unwrap();
    split_protected_ids(rows)
}

fn split_protected_ids(rows: Vec<(Uuid, bool)>) -> (Vec<Uuid>, bool) {
    let prot = rows.iter().any(|(_, flagged)| *flagged);
    (rows.into_iter().map(|(id, _)| id).collect(), prot)
}
