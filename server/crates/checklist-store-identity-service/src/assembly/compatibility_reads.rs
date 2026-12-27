use super::process_identity::{self, ProcessIdentity};
use super::*;
use checklist_store_projects::ReadError;

impl ReadContext<'_> {
    pub async fn compatibility_read(
        &self,
        access: &str,
        project: Option<&str>,
        method: &'static str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let audience = audience(access)?;
        let (mut tx, subject) = self.scoped_snapshot(access, audience).await?;
        compatibility_grant(&mut tx, &subject, project, method).await?;
        let data = match method {
            "diagnostics_summary" => {
                let (snapshot, integrations) = diagnostics(&mut tx, project).await?;
                tx.commit().await?;
                let mut body = build_diagnostics_response(
                    snapshot,
                    process_identity::cached_process_identity(),
                );
                body["integrations"] = integrations;
                return Ok(body);
            }
            "source_execution_get" => {
                let execution = args["execution_id"].as_str().ok_or(Error::InvalidInput)?;
                source_execution(&mut tx, project.ok_or(Error::InvalidInput)?, execution).await?
            }
            _ => return Err(Error::NotFound.into()),
        };
        tx.commit().await?;
        Ok(data)
    }
}

async fn compatibility_grant(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: Option<&str>,
    method: &'static str,
) -> Result<(), Error> {
    if subject.audience == Audience::Owner {
        if method == "diagnostics_summary" && project.is_some() {
            return Err(Error::InvalidInput);
        }
        grants(db, subject, project, None).await?;
        return Ok(());
    }
    let project = project.ok_or(Error::InvalidInput)?;
    require_agent_read(db, subject, project, method).await?;
    if method == "diagnostics_summary" {
        let allowed: bool = sqlx::query_scalar(
            "SELECT agent_rule_changes='allowed' FROM checklist.projects WHERE id=$1",
        )
        .bind(project)
        .fetch_one(db)
        .await?;
        if !allowed {
            return Err(Error::Unauthorized);
        }
    }
    Ok(())
}

async fn require_agent_read(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
    method: &'static str,
) -> Result<(), Error> {
    for action in compatibility_actions(method) {
        match grants(db, subject, Some(project), Some(action)).await {
            Ok(rows) if !rows.is_empty() => return Ok(()),
            Ok(_) | Err(Error::Unauthorized) => (),
            Err(error) => return Err(error),
        }
    }
    Err(Error::Unauthorized)
}

fn compatibility_actions(method: &'static str) -> Vec<AgentAction> {
    let roles: &[&str] = match method {
        "source_execution_get" => &["worker", "reviewer"],
        "diagnostics_summary" => &["worker"],
        _ => &[],
    };
    roles
        .iter()
        .map(|&role| AgentAction {
            role,
            method,
            capability: method,
            permission: Permission::Read,
        })
        .collect()
}

async fn source_execution(
    db: &mut PgConnection,
    project: &str,
    execution: &str,
) -> Result<Value, Error> {
    let record: Option<Value> = sqlx::query_scalar(
        "SELECT details || jsonb_build_object('id',id,'project_id',project_id,'revision',revision,
          'task_id',task_id,'state',state,'created_at',created_at) FROM checklist.workflow_records
         WHERE project_id=$1 AND id=$2 AND family='source_execution'",
    )
    .bind(project)
    .bind(execution)
    .fetch_optional(db)
    .await?;
    Ok(project_execution(record.ok_or(Error::NotFound)?))
}

fn project_execution(mut record: Value) -> Value {
    if let Some(fields) = record.as_object_mut() {
        fields.remove("output_path");
        fields.remove("working_directory");
    }
    record
}

const PROJECT_COUNTS: &str = include_str!("diagnostics_project_counts.sql");
const INSTALL_COUNTS: &str = include_str!("diagnostics_install_counts.sql");
const PROJECT_FAMILIES: &str = include_str!("diagnostics_project_families.sql");
const INSTALL_FAMILIES: &str = include_str!("diagnostics_install_families.sql");
const BACKUP_TELEMETRY: &str = include_str!("diagnostics_backup_telemetry.sql");

struct DiagnosticsSnapshot {
    observed_at: String,
    record_counts: serde_json::Map<String, Value>,
    backup: Option<Value>,
}

async fn table_counts(
    db: &mut PgConnection,
    project: Option<&str>,
) -> Result<serde_json::Map<String, Value>, Error> {
    let counts: Value = match project {
        Some(project) => {
            sqlx::query_scalar(PROJECT_COUNTS)
                .bind(project)
                .fetch_one(db)
                .await?
        }
        None => sqlx::query_scalar(INSTALL_COUNTS).fetch_one(db).await?,
    };
    match counts {
        Value::Object(counts) => Ok(counts),
        _ => Err(Error::Conflict),
    }
}

async fn diagnostics(
    db: &mut PgConnection,
    project: Option<&str>,
) -> Result<(DiagnosticsSnapshot, Value), Error> {
    let mut counts = table_counts(db, project).await?;
    let (project_count, families): (i64, Vec<(String, i64)>) = match project {
        Some(project) => (
            sqlx::query_scalar("SELECT count(*)::bigint FROM checklist.projects WHERE id=$1")
                .bind(project)
                .fetch_one(&mut *db)
                .await?,
            sqlx::query_as(PROJECT_FAMILIES)
                .bind(project)
                .fetch_all(&mut *db)
                .await?,
        ),
        None => (
            sqlx::query_scalar("SELECT count(*)::bigint FROM checklist.projects")
                .fetch_one(&mut *db)
                .await?,
            sqlx::query_as(INSTALL_FAMILIES).fetch_all(&mut *db).await?,
        ),
    };
    counts.insert("project".into(), json!(project_count));
    add_family_counts(&mut counts, families);
    let backup: Option<Value> = if project.is_none() {
        let count: i64 = sqlx::query_scalar(
            "SELECT GREATEST(pg_stat_get_live_tuples(c.oid),COALESCE(NULLIF(c.reltuples,-1)::bigint,0)) \
             FROM pg_catalog.pg_class c WHERE c.oid='checklist.commands'::regclass",
        )
        .fetch_one(&mut *db)
        .await?;
        counts.insert("command_receipt".into(), json!(count));
        Some(
            sqlx::query_scalar(BACKUP_TELEMETRY)
                .fetch_one(&mut *db)
                .await?,
        )
    } else {
        None
    };
    let observed_at: String = sqlx::query_scalar(
        "SELECT to_char(statement_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
    )
    .fetch_one(&mut *db)
    .await?;
    let integrations = load_integrations(db, project).await?;
    let snapshot = DiagnosticsSnapshot {
        observed_at,
        record_counts: counts,
        backup,
    };
    Ok((snapshot, integrations))
}

async fn load_integrations(db: &mut PgConnection, project: Option<&str>) -> Result<Value, Error> {
    use checklist_integration_runner::{DiagnosticsInput, build_integration_diagnostics};
    use checklist_store_integrations as si;
    let map = si::IntegrationStoreError::into_store_error;
    let (settings, connections) = (
        si::get_installation_settings(db).await.map_err(map)?,
        si::list_connections(db, None, None, 200)
            .await
            .map_err(map)?,
    );
    let (links, scope) = match project {
        Some(p) => (
            si::list_links_for_project(db, p).await.map_err(map)?,
            si::CheckRunScopeKind::Project,
        ),
        None => (
            si::list_all_non_removed_links(db).await.map_err(map)?,
            si::CheckRunScopeKind::Global,
        ),
    };
    let latest = si::latest_check_run(db, scope, project)
        .await
        .map_err(map)?;
    let (last_run, active_run) = match latest {
        Some(r)
            if !matches!(
                r.state,
                si::CheckRunState::Succeeded | si::CheckRunState::Failed
            ) =>
        {
            (
                si::latest_finished_check_run(db, scope, project)
                    .await
                    .map_err(map)?,
                Some(r),
            )
        }
        other => (other, None),
    };
    let diag = build_integration_diagnostics(
        &DiagnosticsInput {
            settings,
            last_run,
            active_run,
            links,
            connections,
        },
        time::OffsetDateTime::now_utc(),
    );
    serde_json::to_value(diag).map_err(|_| Error::Conflict)
}

fn build_diagnostics_response(
    snapshot: DiagnosticsSnapshot,
    proc_id: Option<&ProcessIdentity>,
) -> Value {
    let mut body = json!({
        "schema_version": 1, "observed_at": snapshot.observed_at,
        "record_counts": snapshot.record_counts,
        "service": {
            "version": env!("CARGO_PKG_VERSION"), "build_number": 0, "state": "responsive",
            "build_id": service_build_id(option_env!("CHECKLIST_BUILD_COMMIT")),
            "executable_sha256": proc_id.and_then(|id| id.executable_sha256.as_deref()),
            "started_at": proc_id.map(|id| id.started_at.as_str()),
        }
    });
    if let Some(backup) = snapshot.backup {
        body["backup"] = backup;
    }
    body
}

fn service_build_id(commit: Option<&str>) -> &str {
    commit
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("development")
}

fn add_family_counts(counts: &mut serde_json::Map<String, Value>, families: Vec<(String, i64)>) {
    const LABELS: &str = "\
        message request attachment review review_request finding finding_resolution manifest \
        source_capture source_execution checkpoint direction_disposition task_alias \
        policy_revision taxonomy_revision project_context_revision batch_disposition \
        storage_hold cleanup_preview handoff delegation media_review_type \
        media_review_type_revision media_round media_review_context media_context_attention \
        media_item media_candidate media_item_target media_round_manifest media_suggestion \
        media_decision";
    for label in LABELS.split_ascii_whitespace().chain(["other"]) {
        counts.entry(label.to_owned()).or_insert_with(|| json!(0));
    }
    for (family, count) in families {
        let label = if LABELS.split_ascii_whitespace().any(|known| known == family) {
            family.as_str()
        } else {
            "other"
        };
        let previous = counts.get(label).and_then(Value::as_i64).unwrap_or(0);
        counts.insert(label.into(), json!(previous + count));
    }
}

#[cfg(test)]
mod tests;
