//! Stable findings, explicit dispositions and attributed severity history.

use super::validation::{array, distinct, exact_sha};
use super::{Result, Review, attempts, input, targets::Manifest, text};
use checklist_domain::review::Verdict;
use checklist_store_projects::{Fault, id, new_id, revision};
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
pub(super) struct Finding {
    pub id: String,
    pub task: String,
    pub gate: String,
    severity: String,
    pub state: String,
    pub revision: i64,
    pub details: Value,
}

impl Finding {
    fn view(&self) -> Value {
        let mut result = self.details.clone();
        result["id"] = json!(self.id);
        result["task_id"] = json!(self.task);
        result["gate"] = json!(self.gate);
        result["severity"] = json!(self.severity);
        result["state"] = json!(self.state);
        result["revision"] = json!(self.revision);
        result
    }
}

pub(super) async fn load(db: &mut PgConnection, p: &str, finding: &str) -> Result<Finding> {
    sqlx::query_as(
        "SELECT id::text,task_id::text AS task,gate,severity,state,revision::bigint,details FROM checklist.findings
         WHERE project_id=$1 AND id=$2",
    ).bind(p).bind(finding).fetch_optional(db).await?.ok_or_else(|| Fault::code("NOT_FOUND"))
}

pub(super) async fn list(db: &mut PgConnection, work: &Review<'_>) -> Result<Vec<Value>> {
    let rows: Vec<Finding> = sqlx::query_as(
        "SELECT id::text,task_id::text AS task,gate,severity,state,revision::bigint,details FROM checklist.findings
         WHERE project_id=$1 AND task_id=$2 ORDER BY created_at,id LIMIT 500",
    ).bind(work.project).bind(work.task).fetch_all(db).await?;
    Ok(rows.iter().map(Finding::view).collect())
}

pub(super) async fn blockers(
    db: &mut PgConnection,
    work: &Review<'_>,
    gate: Option<&str>,
) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.findings WHERE project_id=$1 AND task_id=$2
           AND ($3::text IS NULL OR gate=$3) AND state='open' AND severity<>'advice')",
    )
    .bind(work.project)
    .bind(work.task)
    .bind(gate)
    .fetch_one(db)
    .await?)
}

async fn evidence(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &Manifest,
    refs: &[Value],
) -> Result<()> {
    if refs.is_empty() {
        return Err(Fault::stale_evidence(
            "finding_refs_missing",
            json!({"manifest_id":manifest.id,"minimum_refs":1}),
            json!({"refs":0}),
            "Cite evidence from the current review target.",
        ));
    }
    let target = &manifest.details["evidence"];
    let artifacts = input(array(target, "artifact_refs", 1_000))?;
    for reference in refs {
        if reference.get("decision_sha256").is_some() {
            checklist_store_review::evidence_target::check_decision_ref(target, &manifest.id, reference)?;
        } else if let Some(capture) = reference["source_capture_id"].as_str() {
            source_reference(target, &manifest.id, reference, capture)?;
        } else {
            validate_artifact_reference(db, work, manifest, reference, artifacts).await?;
        }
    }
    Ok(())
}

/// A source capture reference holds only `source_capture_id` and `sha256`; it never names an artifact.
fn source_reference(target: &Value, manifest: &str, reference: &Value, capture: &str) -> Result<()> {
    if reference.get("artifact_id").is_some() {
        let expected = "a source capture reference holds source_capture_id and sha256; cite an attachment in its own reference";
        return Err(Fault::Rule("INVALID_INPUT", json!({"field":"evidence_refs[].artifact_id","expected":expected})));
    }
    if target["source_capture"]["capture_id"] != capture
        || target["source_capture"]["sha256"] != reference["sha256"]
    {
        return Err(Fault::Rule("REVIEW_TARGET_MISMATCH", checklist_store_core::evidence_mismatch::source_capture_mismatch_details(manifest, capture)));
    }
    Ok(())
}

async fn validate_artifact_reference(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &Manifest,
    reference: &Value,
    artifacts: &[Value],
) -> Result<()> {
    let id = reference.as_str().or_else(|| reference["artifact_id"].as_str());
    let Some(artifact) = artifacts.iter().find(|row| row["artifact_id"].as_str() == id) else {
        let check = checklist_store_review::evidence_attachment::ReviewerReportScope {
            scope: checklist_store_review::evidence_attachment::AttachmentScope { project: work.project, task: work.task, write: work.write },
            manifest: &manifest.id, principal: &work.actor.principal, session: &work.actor.issuer,
        };
        return checklist_store_review::evidence_attachment::reviewer_report_ref(db, check, reference).await;
    };
    if reference.get("sha256").is_some_and(|hash| artifact["sha256"] != *hash) {
        return Err(Fault::stale_evidence(
            "digest_mismatch",
            json!({"artifact_id":artifact["artifact_id"],"sha256":artifact["sha256"]}),
            json!({"sha256":exact_sha(&reference["sha256"]).ok()}),
            "Use the artifact ID and digest from the current review target.",
        ));
    }
    Ok(())
}

fn severity(value: Option<&Value>, field: &str) -> Result<&'static str> {
    match value.and_then(Value::as_str) {
        Some("advice") => Ok("advice"),
        Some("blocking" | "critical" | "high" | "normal" | "low" | "info" | "blocker" | "major" | "minor") => Ok("blocking"),
        None if value.is_none() => Ok("blocking"),
        _ => Err(Fault::Rule("INVALID_INPUT", json!({
            "field":field, "expected":"blocking, advice or a legacy blocking severity"
        }))),
    }
}

pub(super) struct FindingTarget<'a> {
    pub manifest: &'a Manifest,
    pub gate: &'a str,
    pub review: &'a str,
}

pub(super) async fn apply(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
    verdict: Verdict,
    target: FindingTarget<'_>,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let FindingTarget {
        manifest,
        gate,
        review,
    } = target;
    let proposed = super::array_field(args, "findings", 100)?;
    let resolutions = super::array_field(args, "finding_resolutions", 100)?;
    distinct(proposed, "client_ref").map_err(|_| Fault::Rule("INVALID_INPUT", json!({"field":"findings[].client_ref","expected":"distinct non-empty strings"})))?;
    distinct(resolutions, "finding_id").map_err(|_| Fault::Rule("INVALID_INPUT", json!({"field":"finding_resolutions[].finding_id","expected":"distinct finding IDs"})))?;
    let mut resolved = Vec::with_capacity(resolutions.len());
    for row in resolutions {
        let finding = load(db, work.project, id(&row["finding_id"])?).await?;
        if finding.task != work.task || finding.gate != gate || finding.state != "open" {
            return Err(Fault::code("FINDINGS_UNRESOLVED"));
        }
        let disposition = text(row, "disposition", 30)?;
        if !matches!(disposition, "resolved" | "rejected") {
            return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
        }
        let refs = super::array_field(row, "evidence_refs", 100)?;
        evidence(db, work, manifest, refs).await?;
        let detail = json!({"review_id":review,"manifest_id":manifest.id,"reason":text(row, "reason", 8_000)?,
            "evidence_refs":refs,"actor":work.actor.principal,"session_id":work.actor.issuer,"origin":"agent"});
        resolved.push(record_disposition(db, work, &finding, disposition, detail).await?);
    }
    let mut created = Vec::with_capacity(proposed.len());
    for row in proposed {
        let severity = severity(row.get("severity"), "findings[].severity")?;
        if verdict == Verdict::Pass && severity != "advice" {
            return Err(Fault::code("FINDINGS_UNRESOLVED"));
        }
        let refs = super::array_field(row, "evidence_refs", 100)?;
        if !refs.is_empty() {
            evidence(db, work, manifest, refs).await?;
        }
        let finding = new_id();
        let cause = cause(db, work, row, &finding).await?;
        let details = json!({"client_ref":text(row, "client_ref", 512)?,
            "description":text(row, "description", 16_000)?,"evidence_refs":refs,
            "cause_id":cause,"same_cause_as":row["same_cause_as"],"manifest_id":manifest.id,
            "review_id":review,"author":work.actor.principal,"author_session_id":work.actor.issuer});
        sqlx::query(
            "INSERT INTO checklist.findings(project_id,id,revision,task_id,gate,severity,state,first_review_id,created_at,details)
             VALUES($1,$2,1,$3,$4,$5,'open',$6,statement_timestamp(),$7)",
        ).bind(work.project).bind(&finding).bind(work.task).bind(gate)
          .bind(severity).bind(review).bind(details).execute(&mut *db).await?;
        created.push(load(db, work.project, &finding).await?.view());
    }
    if verdict == Verdict::Pass && blockers(db, work, Some(gate)).await? {
        return Err(Fault::code("FINDINGS_UNRESOLVED"));
    }
    Ok((created, resolved))
}

async fn cause(
    db: &mut PgConnection,
    work: &Review<'_>,
    row: &Value,
    finding: &str,
) -> Result<String> {
    Ok(if let Some(earlier) = row.get("same_cause_as") {
        let earlier = load(db, work.project, id(earlier)?).await?;
        if earlier.task != work.task {
            return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
        }
        earlier.details["cause_id"]
            .as_str()
            .unwrap_or(&earlier.id)
            .to_owned()
    } else {
        finding.to_owned()
    })
}

async fn record_disposition(
    db: &mut PgConnection,
    work: &Review<'_>,
    finding: &Finding,
    disposition: &str,
    mut details: Value,
) -> Result<Value> {
    let id = new_id();
    details["id"] = json!(id);
    details["finding_id"] = json!(finding.id);
    details["disposition"] = json!(disposition);
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,parent_id,state,actor,created_at,details)
         VALUES($1,$2,$3,'finding_resolution',1,$4,$5,$6,statement_timestamp(),$7)",
    ).bind(&id).bind(work.project).bind(work.task).bind(&finding.id).bind(disposition).bind(&work.actor.principal)
      .bind(&details).execute(&mut *db).await?;
    sqlx::query(
        "UPDATE checklist.findings SET revision=revision+1,state=$4,latest_resolution_id=$5,
          details=details || jsonb_build_object('latest_resolution_id',$5::text,'resolved_on_manifest_id',$6::text)
         WHERE project_id=$1 AND task_id=$2 AND id=$3 AND state='open'",
    ).bind(work.project).bind(work.task).bind(&finding.id).bind(disposition).bind(&id)
      .bind(details["manifest_id"].as_str()).execute(db).await?;
    Ok(details)
}

pub(super) async fn change(
    db: &mut PgConnection,
    work: &mut Review<'_>,
    method: &str,
    args: &Value,
) -> Result<Value> {
    let finding = load(db, work.project, id(&args["finding_id"])?).await?;
    revision(args, finding.revision)?;
    let reason = text(args, "reason", 8_000)?;
    if method == "finding_waive" {
        if finding.state != "open" {
            return Err(Fault::code("FINDINGS_UNRESOLVED"));
        }
        if work.actor.proof.is_none() && work.settings["policy"]["agent_rule_changes"] != "allowed"
        {
            return Err(Fault::code("POLICY_DENIED"));
        }
        let waiver = if work.actor.proof.is_some() {
            "owner_waiver"
        } else {
            "agent_waiver"
        };
        let details = json!({"reason":reason,"waiver_kind":waiver,"origin":work.actor.origin(),
            "actor":work.actor.principal,"session_id":work.actor.proof.is_none().then_some(&work.actor.issuer),
            "owner_proof_id":work.actor.proof});
        let disposed = record_disposition(db, work, &finding, "waived", details).await?;
        work.event("finding_waived", disposed.clone())?;
        return Ok(disposed);
    }
    if work.actor.proof.is_none() && finding.details["author"] != work.actor.principal {
        let authorized = if let Some(id) = super::attempt_id(&work.ticket) {
            let attempt = attempts::load(db, work.project, id).await?;
            attempt.live_top(&work.claim(), "review").is_ok()
                && attempt.gate.as_deref() == Some(&finding.gate)
                && attempt.session.as_deref() == Some(&work.actor.issuer)
                && attempt.generation == Some(work.actor.generation)
        } else {
            false
        };
        if !authorized {
            return Err(Fault::code("FORBIDDEN"));
        }
    }
    let severity = severity(Some(&args["severity"]), "severity")?;
    if severity == finding.severity {
        return Ok(finding.view());
    }
    let detail = json!({"from":finding.severity,"to":severity,"reason":reason,
        "actor":work.actor.principal,"origin":work.actor.origin(),"owner_proof_id":work.actor.proof});
    sqlx::query(
        "UPDATE checklist.findings SET revision=revision+1,severity=$4,
          details=jsonb_set(details,'{severity_history}',COALESCE(details->'severity_history','[]'::jsonb)
            || jsonb_build_array($5::jsonb),true)
         WHERE project_id=$1 AND task_id=$2 AND id=$3",
    ).bind(work.project).bind(work.task).bind(&finding.id).bind(severity).bind(detail).execute(&mut *db).await?;
    work.event(
        "finding_severity_changed",
        json!({"finding_id":finding.id,"from":finding.severity,"to":severity}),
    )?;
    Ok(load(db, work.project, &finding.id).await?.view())
}
