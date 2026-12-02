use crate::{
    Error,
    projects::{CommandResult, Fault, id, string},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

const GROUP_FIELDS: &str = "g.details || jsonb_build_object('id',g.id,'project_id',g.project_id,
 'kind','triage','key',g.key,'revision',g.revision,'name',g.name,'archived',g.archived,
 'created_at',g.created_at,'updated_at',g.updated_at)";
const FIELDS: &[&str] = &[
    "id",
    "key",
    "revision",
    "project_id",
    "kind",
    "name",
    "purpose",
    "phase",
    "phase_requires_selection",
    "phase_source",
    "members",
    "task_ids",
    "archived",
    "created_at",
    "updated_at",
    "member_count",
    "status_state",
    "status_id",
    "status_name",
    "status_category",
    "derived_status",
    "active_attention",
    "active_navigation",
    "member_warnings",
    "orchestration",
    "orchestration_connection",
    "membership_history",
    "batches",
    "plan",
    "orchestrator",
    "member_counts_by_status",
    "default_exit",
    "archived_at",
    "archive_reason",
];

pub(super) async fn group(db: &mut PgConnection, p: &str, triage: &str) -> Result<Value, Error> {
    let query =
        format!("SELECT {GROUP_FIELDS} FROM checklist.triages g WHERE project_id=$1 AND id=$2");
    sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(p)
        .bind(triage)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
}

pub(crate) async fn project_view(db: &mut PgConnection, p: &str, triage: &str) -> CommandResult {
    let group = group(db, p, triage).await?;
    project_group(db, p, group, &BTreeSet::new()).await
}

#[derive(sqlx::FromRow)]
struct Member {
    task: String,
    data: Value,
    status: Option<String>,
    category: Option<String>,
    name: Option<String>,
    active: bool,
}

async fn project_group(
    db: &mut PgConnection,
    p: &str,
    mut result: Value,
    fields: &BTreeSet<&str>,
) -> CommandResult {
    let triage = result["id"].as_str().ok_or(Error::Conflict)?.to_owned();
    let wants = |name: &str| fields.is_empty() || fields.contains(name);
    let wants_any = |names: &[&str]| names.iter().any(|name| wants(name));
    if wants("phase") && result.get("phase").is_none() {
        result["phase"] = Value::Null;
    }
    result["phase_requires_selection"] = json!(false);
    result["phase_source"] = json!(if result["phase"].is_null() {
        "none"
    } else {
        "history_label"
    });
    if wants_any(&[
        "orchestration",
        "orchestration_connection",
        "active_attention",
        "orchestrator",
        "plan",
    ]) {
        let orchestration: Option<(Value, bool)> = sqlx::query_as(
            "SELECT o.details || jsonb_strip_nulls(jsonb_build_object(
                'id',o.id,'session_id',o.session_id,'revision',o.revision,'started_at',o.started_at,
                'finished_at',o.ended_at,'previous_orchestration_id',o.prior_id,'state',o.state,
                'session_authorization_generation',COALESCE(o.details->>'binding_generation',o.authorization_generation::text),
                'provider',s.provider)), COALESCE(o.ended_at IS NULL AND o.state='active' AND s.state='active'
                AND s.authorization_generation=o.authorization_generation AND sp.status='active'
                AND COALESCE(o.details->'binding_generation',to_jsonb(o.authorization_generation))=to_jsonb(o.authorization_generation)
                AND g.revoked_at IS NULL AND g.issuer_id IS NOT NULL,false)
             FROM checklist.triage_orchestrations o JOIN checklist.sessions s ON s.id=o.session_id
             LEFT JOIN checklist.session_projects sp ON sp.project_id=o.project_id AND sp.session_id=o.session_id
             LEFT JOIN checklist.project_grants g ON g.project_id=o.project_id AND g.issuer_id=o.session_id
             WHERE o.project_id=$1 AND o.triage_id=$2 ORDER BY (o.ended_at IS NULL) DESC,o.started_at DESC,o.id DESC LIMIT 1",
        ).bind(p).bind(&triage).fetch_optional(&mut *db).await?;
        let mut active = false;
        result["orchestrator"] = Value::Null;
        if let Some((orchestration, current)) = orchestration {
            if orchestration["state"] == "active" {
                active = true;
                result["orchestrator"] = json!({"session_id":orchestration["session_id"],"orchestration_id":orchestration["id"],
                    "provider":orchestration["provider"],"actor_display":orchestration["actor_display"],"started_at":orchestration["started_at"]});
                result["orchestration_connection"] = json!(if current {
                    "current"
                } else {
                    "recovery_required"
                });
            }
            result["orchestration"] = orchestration;
        }
        result["plan"] = json!(!active);
    }
    if wants_any(&[
        "members",
        "task_ids",
        "member_count",
        "status_state",
        "status_id",
        "status_name",
        "status_category",
        "derived_status",
        "active_attention",
        "active_navigation",
        "member_counts_by_status",
    ]) {
        let members: Vec<Member> = sqlx::query_as(
            "SELECT m.task_id::text AS task, jsonb_strip_nulls(jsonb_build_object(
               'task_id',m.task_id,'membership_id',m.id,'joined_at',m.joined_at,'join_reason',m.details->>'join_reason',
               'return_triage_id',m.details->>'return_triage_id',
               'updated_at',COALESCE(m.details->'updated_at',to_jsonb(m.joined_at)))) AS data,
               t.status_id::text AS status,s.category,s.name,COALESCE(t.active_attempt_id IS NOT NULL OR s.category='active',false) AS active
             FROM checklist.triage_memberships m JOIN checklist.tickets t ON (t.project_id,t.id)=(m.project_id,m.task_id)
             LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
             WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL ORDER BY m.joined_at,m.id",
        ).bind(p).bind(&triage).fetch_all(&mut *db).await?;
        let counts = members.iter().fold(BTreeMap::new(), |mut counts, member| {
            *counts
                .entry(member.category.as_deref().unwrap_or("unknown"))
                .or_insert(0) += 1;
            counts
        });
        let statuses = members
            .iter()
            .filter_map(|m| m.status.as_deref())
            .collect::<BTreeSet<_>>();
        let (state, label, status_id, category) = if members.is_empty() {
            ("empty", "Empty", None, "empty")
        } else if statuses.len() == 1 {
            let first = members
                .iter()
                .find(|m| m.status.is_some())
                .ok_or(Error::Conflict)?;
            (
                "uniform",
                first.name.as_deref().unwrap_or("Unknown"),
                first.status.as_deref(),
                first.category.as_deref().unwrap_or("unknown"),
            )
        } else {
            ("mixed", "Mixed", None, "mixed")
        };
        result["members"] = json!(
            members
                .iter()
                .map(|member| &member.data)
                .collect::<Vec<_>>()
        );
        result["task_ids"] = json!(
            members
                .iter()
                .map(|member| &member.task)
                .collect::<Vec<_>>()
        );
        result["member_count"] = json!(members.len());
        result["status_state"] = json!(state);
        result["status_id"] = json!(status_id);
        result["status_name"] = json!(label);
        result["status_category"] = json!(category);
        result["derived_status"] =
            json!({"kind":state,"label":label,"status_id":status_id,"member_count":members.len()});
        result["member_counts_by_status"] = json!(counts);
        result["active_navigation"] = json!(result["archived"] != true && !members.is_empty());
        result["active_attention"] = json!(
            result["archived"] != true
                && (result["plan"] == false || members.iter().any(|m| m.active))
        );
    }
    if wants("membership_history") {
        let history: Vec<Value> = sqlx::query_scalar(
            "SELECT m.details || jsonb_build_object('id',m.id,'project_id',m.project_id,'triage_id',m.triage_id,
              'task_id',m.task_id,'actor',m.actor,'revision',m.revision,'joined_at',m.joined_at,
              'exit',CASE WHEN m.exited_at IS NOT NULL THEN COALESCE(m.details->'exit','{}'::jsonb) ||
                jsonb_build_object('id',m.exit_id,'reason',m.exit_reason,'exited_at',m.exited_at) END)
             FROM checklist.triage_memberships m WHERE m.project_id=$1 AND m.triage_id=$2
             ORDER BY m.joined_at,m.id",
        ).bind(p).bind(&triage).fetch_all(&mut *db).await?;
        result["membership_history"] = json!(history);
    }
    if wants("batches") {
        let batches: Vec<Value> = sqlx::query_scalar(
            "SELECT b.details || jsonb_build_object('batch_id',b.id,'phase',b.phase,'triage_revision',b.triage_revision,
                'policy_revision',b.policy_revision,'created_at',b.created_at,'digest',encode(b.digest,'hex'),
                'task_ids',COALESCE((SELECT jsonb_agg(m.task_id ORDER BY m.ordinal) FROM checklist.batch_members m
                  WHERE m.project_id=b.project_id AND m.batch_id=b.id),'[]'::jsonb))
             FROM checklist.batches b WHERE b.project_id=$1 AND b.triage_id=$2 ORDER BY b.created_at,b.id",
        ).bind(p).bind(&triage).fetch_all(&mut *db).await?;
        result["batches"] = json!(batches);
    }
    if wants("member_warnings") {
        result["member_warnings"] = json!([]);
    }
    if !fields.is_empty() {
        result
            .as_object_mut()
            .ok_or(Error::Conflict)?
            .retain(|key, _| fields.contains(key.as_str()));
    }
    Ok(result)
}

pub(crate) async fn list(db: &mut PgConnection, p: &str, args: &Value) -> CommandResult {
    let triage = args.get("triage_id").map(id).transpose()?;
    let key = args
        .get("key")
        .map(|v| string(v, 4000, false))
        .transpose()?;
    let mut fields = BTreeSet::new();
    if let Some(value) = args.get("fields") {
        let requested = value
            .as_array()
            .filter(|f| f.len() <= 200)
            .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        for field in requested {
            let field = field
                .as_str()
                .filter(|name| FIELDS.contains(name))
                .ok_or_else(|| Fault::Rule("INVALID_INPUT", json!({"valid_fields":FIELDS})))?;
            fields.insert(field);
        }
        if !fields.is_empty() {
            fields.extend(["id", "key", "revision"]);
        }
    }
    if let Some(triage) = triage {
        group(db, p, triage).await?;
    }
    let query = format!(
        "SELECT {GROUP_FIELDS} FROM checklist.triages g WHERE project_id=$1
        AND ($2::text IS NULL OR id=$2) AND ($3::text IS NULL OR lower(key)=lower($3))
        ORDER BY storage_order"
    );
    let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(p)
        .bind(triage)
        .bind(key)
        .fetch_all(&mut *db)
        .await?;
    if key.is_some() && rows.len() > 1 {
        let matches: Vec<_> = rows
            .iter()
            .map(|row| json!({"id":row["id"],"key":row["key"],"title":row["name"]}))
            .collect();
        return Err(Fault::Rule("AMBIGUOUS_GROUP", json!({"matches":matches})));
    }
    let mut groups = Vec::with_capacity(rows.len());
    for row in rows {
        groups.push(project_group(db, p, row, &fields).await?);
    }
    Ok(json!({"groups":groups}))
}
