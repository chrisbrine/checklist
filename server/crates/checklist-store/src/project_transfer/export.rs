use super::history;
use crate::{
    Error,
    projects::{Fault, read_receipt_payload},
};
use checklist_domain::project_transfer::{MAX_DOCUMENT, project_history};
use futures_util::TryStreamExt;
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

const MAX_ROWS: usize = 30_000;
const MEDIA: &[&str] = &[
    "media_review_type",
    "media_review_type_revision",
    "media_round",
    "media_round_manifest",
    "media_review_context",
    "media_context_attention",
    "media_context_reconciliation",
    "media_item",
    "media_item_target",
    "media_candidate",
    "media_owner_decision",
    "media_suggestion",
    "media_rework_link",
    "media_intake",
    "media_intake_plan",
    "media_intake_row",
    "media_intake_chunk",
    "media_bulk_operation",
    "media_bulk_chunk",
];
const IMMUTABLE_MEDIA: &[&str] = &[
    "media_review_type_revision",
    "media_round_manifest",
    "media_review_context",
    "media_context_reconciliation",
    "media_item_target",
    "media_candidate",
    "media_owner_decision",
    "media_suggestion",
    "media_intake_plan",
    "media_intake_chunk",
    "media_bulk_operation",
    "media_bulk_chunk",
];
const RELATED: &[&str] = &[
    "import_record",
    "import_receipt",
    "policy_revision",
    "task_alias",
    "finding_resolution",
    "manifest",
    "session",
    "profiles",
    "task_session",
    "source_capture",
    "source_execution",
    "batch_claim",
    "batch_disposition",
    "triage_membership_interval",
    "triage_membership_exit",
    "project_context_revision",
    "checkpoint",
    "policy_proposal",
    "taxonomy_revision",
    "storage_job",
    "storage_hold",
    "events",
];

// Canonical record properties stored as ordinary columns. The remaining
// properties come from the family's retained record body, never SQL internals.
const STANDARD: &[(&str, &str, &[&str])] = &[
    (
        "status",
        "statuses",
        &[
            "name",
            "category",
            "color",
            "sort_order",
            "retired",
            "updated_at",
        ],
    ),
    ("tag", "tags", &["name", "color", "sort_order", "retired"]),
    (
        "relation",
        "relations",
        &[
            "source_task_id",
            "target_task_id",
            "relation",
            "required",
            "state",
            "created_at",
        ],
    ),
    (
        "attachment",
        "attachments",
        &[
            "task_id",
            "artifact_id",
            "name",
            "mode",
            "availability",
            "sha256",
            "size",
            "keep_original",
            "unlinked",
            "created_at",
        ],
    ),
    (
        "attempt",
        "attempts",
        &[
            "task_id",
            "session_id",
            "principal",
            "phase",
            "state",
            "parent_attempt_id",
            "review_request_id",
            "manifest_id",
            "gate",
            "return_triage_id",
            "policy_revision",
            "started_at",
            "ended_at",
        ],
    ),
    (
        "review_request",
        "review_requests",
        &[
            "task_id",
            "manifest_id",
            "gate",
            "state",
            "prior_request_id",
            "created_at",
            "closed_at",
        ],
    ),
    (
        "review",
        "reviews",
        &[
            "task_id",
            "review_request_id",
            "manifest_id",
            "actor",
            "gate",
            "verdict",
            "created_at",
            "supersedes_verdict_id",
        ],
    ),
    (
        "finding",
        "findings",
        &[
            "task_id",
            "gate",
            "severity",
            "state",
            "first_review_id",
            "latest_resolution_id",
            "created_at",
        ],
    ),
    (
        "direction_disposition",
        "direction_dispositions",
        &[
            "task_id",
            "direction_id",
            "attempt_id",
            "disposition",
            "actor",
            "created_at",
        ],
    ),
    (
        "message",
        "messages",
        &[
            "task_id",
            "triage_id",
            "epic_id",
            "reply_to",
            "conversation_id",
            "author",
            "author_session_id",
            "origin",
            "kind",
            "audience",
            "body",
            "requires_action",
            "pickup_pending",
            "created_at",
        ],
    ),
    (
        "delivery",
        "deliveries",
        &[
            "message_id",
            "recipient_session_id",
            "recipient_attempt_id",
            "recipient_role",
            "state",
            "push_state",
            "hook_state",
            "created_at",
            "acknowledged_at",
            "updated_at",
            "external_outcome",
            "deduplication_ref",
        ],
    ),
];

pub async fn capture(db: &mut PgConnection, project: &str, row: &Value) -> Result<Value, Fault> {
    let time: String = sqlx::query_scalar("SELECT to_jsonb(statement_timestamp()) #>> '{}'")
        .fetch_one(&mut *db)
        .await?;
    let mut project_record = record(
        row,
        &[
            "name",
            "key_prefix",
            "archived",
            "policy_revision",
            "taxonomy_revision",
            "settings_revision",
            "context_revision",
            "next_epic_number",
            "next_triage_number",
            "created_at",
            "updated_at",
        ],
    );
    project_record["project_id"] = json!(project);
    project_record["next_number"] = row["next_ticket_number"].clone();
    project_record["policy"]["agent_rule_changes"] = row["agent_rule_changes"].clone();
    let mut document = Document::new(project_history(project_record), time)?;

    let mut tickets = sqlx::query_scalar::<_,Value>(
        "SELECT to_jsonb(t)||jsonb_build_object('order',t.sort_order,'tag_ids',
           COALESCE((SELECT jsonb_agg(tag_id ORDER BY tag_id) FROM checklist.ticket_tags i
             WHERE (i.project_id,i.ticket_id)=(t.project_id,t.id)),'[]'::jsonb))
         FROM checklist.tickets t WHERE project_id=$1 AND NOT purged ORDER BY storage_order LIMIT 30001",
    )
    .bind(project).fetch(&mut *db);
    while let Some(row) = tickets.try_next().await? {
        document.row(
            "task",
            record(
                &row,
                &[
                    "key",
                    "epic_id",
                    "status_id",
                    "active_attempt_id",
                    "current_manifest_id",
                    "title",
                    "brief",
                    "kind",
                    "readiness",
                    "priority",
                    "order",
                    "assigned_session_id",
                    "assigned_owner",
                    "archived",
                    "trashed",
                    "created_at",
                    "updated_at",
                    "closed_at",
                    "tag_ids",
                ],
            ),
        )?;
    }
    drop(tickets);

    let mut groups = sqlx::query_scalar::<_,Value>(
        "SELECT row FROM (
           SELECT storage_order,to_jsonb(e)||jsonb_build_object('kind','epic') AS row
             FROM checklist.epics e WHERE project_id=$1
           UNION ALL
           SELECT storage_order,to_jsonb(t)||jsonb_build_object('kind','triage','task_ids',
             COALESCE((SELECT jsonb_agg(task_id ORDER BY joined_at,m.id) FROM checklist.triage_memberships m
               WHERE (m.project_id,m.triage_id)=(t.project_id,t.id) AND exited_at IS NULL),'[]'::jsonb))
             FROM checklist.triages t WHERE project_id=$1
         ) grouped ORDER BY storage_order LIMIT 30001",
    )
    .bind(project).fetch(&mut *db);
    while let Some(row) = groups.try_next().await? {
        document.row(
            "group",
            record(
                &row,
                &[
                    "key",
                    "kind",
                    "name",
                    "archived",
                    "task_ids",
                    "created_at",
                    "updated_at",
                ],
            ),
        )?;
    }
    drop(groups);

    for &(family, table, columns) in STANDARD {
        let sql = format!(
            "SELECT to_jsonb(r) FROM checklist.{table} r
             WHERE project_id=$1 ORDER BY id LIMIT 30001"
        );
        let mut rows = sqlx::query_scalar::<_, Value>(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(project)
            .fetch(&mut *db);
        while let Some(row) = rows.try_next().await? {
            let mut row = record(&row, columns);
            if family == "attachment" {
                hex_digest(&mut row, "sha256");
                row["bytes_included"] = json!(false);
            }
            if family == "relation"
                && row["target_legacy_ref"].is_string()
                && row["target_task_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("unresolved:"))
            {
                row.as_object_mut()
                    .ok_or(Error::Conflict)?
                    .remove("target_task_id");
            }
            document.row(family, row)?;
        }
    }

    for &(family, sql, columns) in JOINS {
        let mut rows = sqlx::query_scalar::<_, Value>(sql)
            .bind(project)
            .fetch(&mut *db);
        while let Some(row) = rows.try_next().await? {
            let mut row = record(&row, columns);
            match family {
                "batch" => hex_digest(&mut row, "digest"),
                "request" => hex_digest(&mut row, "target_digest"),
                _ => {}
            }
            document.row(family, row)?;
        }
    }

    detached_rows(db, project, &mut document).await?;

    let mut events = sqlx::query_scalar::<_, Value>(
        "SELECT jsonb_build_object('id',id,'entity_id',COALESCE(entity_id,''),
            'actor',actor,'kind',kind,'occurred_at',occurred_at,'data',payload)
         FROM checklist.events WHERE project_id=$1 ORDER BY seq LIMIT 30001",
    )
    .bind(project)
    .fetch(&mut *db);
    while let Some(event) = events.try_next().await? {
        document.row("events", event)?;
    }
    drop(events);
    for record in history::rows(db, project, None).await? {
        document.row("import_record", record)?;
    }
    document.finish()
}

// Join typed associations before shaping and redacting the canonical rows.
const JOINS: &[(&str, &str, &[&str])] = &[
    ("session",
        "SELECT to_jsonb(s)||jsonb_build_object('project_ids',jsonb_build_array($1::text),'details',
            s.details-ARRAY['workspace','host_identity_ref','adapter_registry_id','machine_id'])
         FROM checklist.session_projects p JOIN checklist.sessions s ON s.id=p.session_id
         WHERE p.project_id=$1 ORDER BY s.id LIMIT 30001",
        &["principal", "provider", "parent_session_id", "state", "last_seen", "ended_at", "project_ids"]),
    ("triage_membership_interval",
        "SELECT to_jsonb(m)||jsonb_build_object(
             'revision',GREATEST(m.revision - (m.exit_id IS NOT NULL)::int,1),
             'details',jsonb_build_object('membership_snapshot',
               jsonb_build_object('membership_id',m.id,'task_id',m.task_id,'joined_at',m.joined_at))
               || (m.details-'exit'))
         FROM checklist.triage_memberships m WHERE m.project_id=$1 ORDER BY m.id LIMIT 30001",
        &["triage_id", "task_id", "joined_at", "actor"]),
    ("triage_membership_exit",
        "SELECT jsonb_build_object('details',COALESCE(m.details->'exit','{}') ||
            jsonb_strip_nulls(jsonb_build_object(
              'triage_key',COALESCE(m.details->'exit'->'triage_key',m.details->'triage_key',to_jsonb(t.key)),
              'triage_name',COALESCE(m.details->'exit'->'triage_name',m.details->'triage_name',to_jsonb(t.name)),
              'previous_membership',COALESCE(m.details->'exit'->'previous_membership',m.details->'membership_snapshot',
                jsonb_build_object('membership_id',m.id,'task_id',m.task_id,'joined_at',m.joined_at)))),
            'id',m.exit_id,'project_id',m.project_id,'revision',1,'membership_id',m.id,
            'task_id',m.task_id,'triage_id',m.triage_id,'exited_at',m.exited_at,'reason',m.exit_reason,
            'actor',COALESCE(m.details->'exit'->>'actor',m.actor))
         FROM checklist.triage_memberships m JOIN checklist.triages t
           ON (t.project_id,t.id)=(m.project_id,m.triage_id)
         WHERE m.project_id=$1 AND m.exit_id IS NOT NULL ORDER BY m.exit_id LIMIT 30001",
        &["membership_id", "task_id", "triage_id", "exited_at", "reason", "actor"]),
    ("conversation",
        "SELECT to_jsonb(c)||jsonb_build_object('participants',COALESCE((
            SELECT jsonb_agg(p.session_id ORDER BY p.session_id)
            FROM checklist.conversation_participants p
            WHERE (p.project_id,p.conversation_id)=(c.project_id,c.id)),'[]'::jsonb))
         FROM checklist.conversations c WHERE c.project_id=$1 ORDER BY c.id LIMIT 30001",
        &["participants", "owner_participant", "created_at"]),
    ("request",
        "SELECT to_jsonb(r)||jsonb_build_object('details',r.details||r.form,
            'requester',r.requester_label,'responses',COALESCE((
            SELECT jsonb_agg(s.payload||jsonb_build_object('id',s.id,'revision',s.revision,
                'form_revision',s.form_revision,'origin',s.origin,'created_at',s.created_at)
                ORDER BY s.created_at,s.id) FROM checklist.request_responses s
            WHERE (s.project_id,s.request_id)=(r.project_id,r.id)),'[]'::jsonb))
         FROM checklist.human_requests r WHERE r.project_id=$1 ORDER BY r.id LIMIT 30001",
        &["task_id", "requester_session_id", "requester", "form_revision", "target_attachment_id",
          "target_manifest_id", "target_digest", "blocking", "state", "owner_snoozed", "created_at",
          "updated_at", "responses"]),
    ("batch",
        "SELECT to_jsonb(b)||jsonb_build_object('members',COALESCE((
            SELECT jsonb_agg(s.snapshot ORDER BY s.ordinal) FROM checklist.batch_members s
            WHERE (s.project_id,s.batch_id)=(b.project_id,b.id)),'[]'::jsonb))
         FROM checklist.batches b WHERE b.project_id=$1 ORDER BY b.id LIMIT 30001",
        &["triage_id", "phase", "policy_revision", "triage_revision", "digest", "created_at", "members"]),
    ("storage_job",
        "SELECT to_jsonb(j) FROM checklist.storage_jobs j WHERE project_id=$1
         AND (kind='media_attachment_owner' OR kind='attachment_import'
             AND jsonb_typeof(details->'attachment_owner_id')='string') ORDER BY id LIMIT 30001",
        &["task_id", "kind", "state", "created_at", "updated_at", "completed_at"]),
    ("storage_hold",
        "SELECT to_jsonb(h)||jsonb_build_object(
             'owner_id',COALESCE(h.details->>'owner_id',h.owner_reference_id))
         FROM checklist.storage_holds h
         WHERE h.project_id=$1 AND h.kind='media_reference' ORDER BY h.id LIMIT 30001",
        &["attachment_id", "owner_id", "kind", "state", "expires_at"]),
];

async fn detached_rows(
    db: &mut PgConnection,
    project: &str,
    document: &mut Document,
) -> Result<(), Fault> {
    let mut after = None::<(String, String)>;
    loop {
        let rows: Vec<(String, String, Value, Option<Uuid>)> =
            sqlx::query_as(include_str!("export_detached.sql"))
                .bind(project)
                .bind(after.as_ref().map(|row| row.0.as_str()))
                .bind(after.as_ref().map(|row| row.1.as_str()))
                .fetch_all(&mut *db)
                .await?;
        if rows.is_empty() {
            break;
        }
        for (id, family, mut row, payload_id) in rows {
            after = Some((id, family.clone()));
            let payload = match payload_id {
                Some(id) if family != "import_receipt" => Some(read_receipt_payload(db, id).await?),
                _ => None,
            };
            let fields: &[&str] = match family.as_str() {
                "manifest" => {
                    if let Some(evidence) = payload {
                        row["details"]["evidence"] = evidence;
                    }
                    &[
                        "task_id",
                        "attempt_id",
                        "digest",
                        "acceptance_revision",
                        "policy_revision",
                        "created_at",
                        "contributors",
                    ][..]
                }
                "policy_revision" | "project_context_revision" | "taxonomy_revision" => {
                    merge_details(&mut row, payload)?;
                    let field = if family == "project_context_revision" {
                        "project_revision"
                    } else {
                        &family
                    };
                    row["details"][field] = row["version"].clone();
                    &["created_at"]
                }
                family if MEDIA.contains(&family) => {
                    merge_details(&mut row, payload)?;
                    for (field, column) in [("created_at", "authored_at"), ("origin", "origin")] {
                        if row["details"].get(field).is_none() && !row[column].is_null() {
                            row["details"][field] = row[column].clone();
                        }
                    }
                    &["type_id", "round_id", "item_id", "task_id", "state"]
                }
                "profiles" => {
                    merge_details(&mut row, payload)?;
                    &["created_at"]
                }
                "import_receipt" => {
                    if let Some(details) = row["details"].as_object_mut() {
                        for name in ["post_digest", "import_event", "previous_project"] {
                            details.remove(name);
                        }
                    }
                    &["state", "actor", "created_at"]
                }
                _ => {
                    merge_details(&mut row, payload)?;
                    if let Some(parent) = row.get("parent_id").filter(|id| id.is_string()) {
                        let name = match family.as_str() {
                            "task_session" => "session_id",
                            "finding_resolution" => "finding_id",
                            "batch_claim" | "batch_disposition" => "batch_id",
                            "checkpoint" | "source_capture" | "source_execution" => "attempt_id",
                            _ => "parent_id",
                        };
                        row["details"][name] = parent.clone();
                    }
                    match family.as_str() {
                        "source_capture" => {
                            if row["details"].get("captured_at").is_none()
                                && !row["created_at"].is_null()
                            {
                                row["details"]["captured_at"] = row["created_at"].clone();
                            }
                            &["task_id", "state", "actor"]
                        }
                        "finding_resolution" | "batch_disposition" => {
                            if let Some(disposition) =
                                row.get("state").filter(|value| value.is_string())
                            {
                                row["details"]["disposition"] = disposition.clone();
                            }
                            &["task_id", "actor", "created_at"]
                        }
                        _ => &["task_id", "state", "actor", "created_at"],
                    }
                }
            };
            document.row(&family, record(&row, fields))?;
        }
    }
    Ok(())
}

fn merge_details(row: &mut Value, payload: Option<Value>) -> Result<(), Error> {
    if let Some(Value::Object(mut payload)) = payload {
        let details = row["details"].as_object_mut().ok_or(Error::Conflict)?;
        // Detached bodies carry exact values. Inline fields are the index or
        // the portion of an older migrated record that fit in its row.
        details.append(&mut payload);
    } else if payload.is_some() {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn record(row: &Value, columns: &[&str]) -> Value {
    let mut body = row["details"].as_object().cloned().unwrap_or_default();
    for &name in ["id", "project_id", "revision"].iter().chain(columns) {
        if let Some(value) = row.get(name).filter(|value| !value.is_null()) {
            body.insert(name.into(), value.clone());
        }
    }
    Value::Object(body)
}

fn hex_digest(row: &mut Value, field: &str) {
    if let Some(digest) = row[field].as_str().and_then(|s| s.strip_prefix("\\x")) {
        row[field] = json!(digest);
    }
}

struct Document {
    families: Map<String, Value>,
    bytes: usize,
    rows: usize,
}

impl Document {
    fn new(project: Value, time: String) -> Result<Self, Error> {
        let bytes = encoded_size(&project)?;
        let mut families = Map::from_iter([
            ("format".into(), json!("checklist-project")),
            ("schema_version".into(), json!(1)),
            ("exported_at".into(), json!(time)),
            ("project".into(), project),
            (
                "file_manifest".into(),
                json!({"managed_bytes_included":false}),
            ),
        ]);
        for family in MEDIA
            .iter()
            .chain(RELATED)
            .copied()
            .chain(STANDARD.iter().map(|row| row.0))
            .chain(JOINS.iter().map(|row| row.0))
            .chain(["task", "group"])
        {
            families.insert(family.into(), json!([]));
        }
        Ok(Self {
            families,
            bytes,
            rows: 1,
        })
    }

    fn row(&mut self, family: &str, value: Value) -> Result<(), Fault> {
        let value = project_history(value);
        self.bytes += encoded_size(&value)? + 1;
        self.rows += 1;
        self.limits()?;
        self.families
            .get_mut(family)
            .and_then(Value::as_array_mut)
            .ok_or(Error::Conflict)?
            .push(value);
        Ok(())
    }

    fn limits(&self) -> Result<(), Fault> {
        if self.bytes > MAX_DOCUMENT || self.rows > MAX_ROWS {
            return Err(Fault::code("RESULT_TOO_LARGE"));
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Value, Fault> {
        const INCOMPLETE: &str = "MEDIA_CAPTURE_INCOMPLETE";
        let jobs = self.families["storage_job"]
            .as_array()
            .ok_or(Error::Conflict)?;
        let pending: Vec<_> = jobs
            .iter()
            .filter(|job| job["kind"] == "attachment_import" && job["state"] != "committed")
            .map(|job| &job["id"])
            .collect();
        self.families.insert(
            "media_capture".into(),
            json!({
                "format":1,"staging_bytes_included":false,"ownership":"committed_only",
                "uncommitted_import_job_ids":pending
            }),
        );
        let records = self
            .families
            .iter()
            .filter_map(|(family, rows)| rows.as_array().map(|rows| (family.as_str(), rows)))
            .flat_map(|(family, rows)| {
                rows.iter()
                    .filter_map(move |row| Some(((family, row["id"].as_str()?), row)))
            })
            .chain(std::iter::once((
                (
                    "project",
                    self.families["project"]["id"]
                        .as_str()
                        .ok_or(Error::Conflict)?,
                ),
                &self.families["project"],
            )))
            .collect::<BTreeMap<_, _>>();
        let find = |family, id: &Value| {
            id.as_str()
                .and_then(|id| records.get(&(family, id)).copied())
                .ok_or(Fault::code(INCOMPLETE))
        };
        for job in self.families["storage_job"]
            .as_array()
            .ok_or(Error::Conflict)?
        {
            if job["kind"] == "attachment_import" {
                let owner = find("storage_job", &job["attachment_owner_id"])?;
                if owner["kind"] != "media_attachment_owner"
                    || owner["owner_kind"] != job["attachment_owner_kind"]
                {
                    return Err(Fault::code(INCOMPLETE));
                }
            }
        }
        for hold in self.families["storage_hold"]
            .as_array()
            .ok_or(Error::Conflict)?
        {
            let owner = find("storage_job", &hold["owner_id"])?;
            let attachment = find("attachment", &hold["attachment_id"])?;
            if owner["kind"] != "media_attachment_owner"
                || owner["owner_kind"] != hold["owner_kind"]
                || attachment["mode"] != "managed"
                || !hold["sha256"].is_string()
                || !hold["size"].is_u64()
                || hold["sha256"] != attachment["sha256"]
                || hold["size"] != attachment["size"]
            {
                return Err(Fault::code(INCOMPLETE));
            }
        }
        for family in MEDIA {
            for row in self.families[*family].as_array().ok_or(Error::Conflict)? {
                for reference in row["record_references"]
                    .as_array()
                    .ok_or(Fault::code(INCOMPLETE))?
                {
                    let family = reference["type"].as_str().ok_or(Fault::code(INCOMPLETE))?;
                    let target = find(family, &reference["id"])?;
                    match reference.get("revision") {
                        Some(revision) if revision == &target["revision"] => {}
                        None if !IMMUTABLE_MEDIA.contains(&family) => {}
                        _ => return Err(Fault::code(INCOMPLETE)),
                    }
                }
            }
        }
        Ok(Value::Object(self.families))
    }
}

fn encoded_size(value: &Value) -> Result<usize, Error> {
    Ok(serde_json::to_vec(value)
        .map_err(|_| Error::InvalidInput)?
        .len())
}
