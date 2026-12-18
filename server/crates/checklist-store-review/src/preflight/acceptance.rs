//! Read-only acceptance coverage and check-runner provenance preflight checks (CL-660).
use super::{Collector, SubmitBodyCtx, default_next_step};
use crate::{claim, evidence_attachment::{self, AttachmentScope}, rubric, submit_prepare::db as shared_db, validation};
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn validate_acceptance(db: &mut PgConnection, ctx: &SubmitBodyCtx<'_>, payload: &Value, col: &mut Collector) -> Result<(), Fault> {
    let (Some(task), Some(ticket)) = (ctx.task, ctx.ticket) else {
        col.unavailable("acceptance_evidence", "Ticket unavailable to evaluate acceptance coverage");
        return Ok(());
    };
    let before = col.error_count();
    let Some((norm, uncov)) = eval_acceptance_coverage(ctx, ticket, payload, col)? else { return Ok(()); };
    record_uncovered_items(&uncov, col);
    check_normalized_refs(db, ctx, task, &payload["evidence_manifest"], &norm, col).await?;
    col.err("acceptance_evidence", rubric::verify_owner_proofs(db, ctx.project, task, ctx.owner, &norm).await)?;
    col.check("acceptance_evidence", col.error_count() == before, None);
    Ok(())
}

type CoveragePair = (Vec<Value>, Vec<Value>);

fn eval_acceptance_coverage(ctx: &SubmitBodyCtx<'_>, ticket: &Value, payload: &Value, col: &mut Collector) -> Result<Option<CoveragePair>, Fault> {
    let checks = col.inv(validation::array_at(&payload["evidence_manifest"], "checks", "evidence_manifest.checks", 100))?.unwrap_or(&[]);
    let Some(map) = col.inv(validation::array_at(payload, "acceptance_evidence", "acceptance_evidence", 1_000))? else {
        col.check("acceptance_evidence", false, None);
        return Ok(None);
    };
    if ctx.owner && payload.get("acceptance_evidence").is_none() {
        col.check("acceptance_evidence", true, None);
        return Ok(None);
    }
    let Some(res) = col.inv(validation::coverage(validation::array(ticket, "acceptance", 1_000).unwrap_or(&[]), map, checks))? else {
        col.check("acceptance_evidence", false, None);
        return Ok(None);
    };
    Ok(Some(res))
}

fn record_uncovered_items(uncov: &[Value], col: &mut Collector) {
    for r in uncov {
        let i = r["item_index"].as_u64().unwrap_or_else(|| r["item"].as_u64().unwrap_or(1).saturating_sub(1));
        col.add_missing(r.clone());
        col.push(
            &format!("acceptance_evidence[{i}]"), "error", "ACCEPTANCE_EVIDENCE_MISSING",
            r["reason"].as_str().unwrap_or("Acceptance item is missing required evidence."),
            json!({"missing_evidence": r, "next_step": default_next_step("ACCEPTANCE_EVIDENCE_MISSING", &json!({}))}),
        );
    }
}

async fn check_normalized_refs(
    db: &mut PgConnection, ctx: &SubmitBodyCtx<'_>, task: &str, ev: &Value, norm: &[Value], col: &mut Collector,
) -> Result<(), Fault> {
    let scope = AttachmentScope { project: ctx.project, task, write: false };
    for r in norm {
        let path = format!("acceptance_evidence[{}]", usize::try_from(r["item"].as_u64().unwrap_or(0)).unwrap_or(0));
        for er in validation::array(r, "evidence_refs", 100).unwrap_or(&[]) {
            check_acc_ref(db, (ctx, scope), (ev, er), &path, col).await?;
        }
    }
    Ok(())
}

async fn check_acc_ref(
    db: &mut PgConnection, (ctx, scope): (&SubmitBodyCtx<'_>, AttachmentScope<'_>), (ev, r): (&Value, &Value), path: &str, col: &mut Collector,
) -> Result<(), Fault> {
    if !matches!(r["kind"].as_str(), Some("attachment" | "check_runner_report")) { return Ok(()); }
    let Some(aid) = r["attachment_id"].as_str() else { return Ok(()); };
    if col.err(path, evidence_attachment::attachment(db, scope, aid, &r["sha256"]).await)?.is_none() || r["kind"] != "check_runner_report" {
        return Ok(());
    }
    verify_check_runner_provenance(db, (ctx, scope), (ev, r, aid), path, col).await
}

async fn verify_check_runner_provenance(
    db: &mut PgConnection, (ctx, scope): (&SubmitBodyCtx<'_>, AttachmentScope<'_>), (ev, r, aid): (&Value, &Value, &str), path: &str, col: &mut Collector,
) -> Result<(), Fault> {
    let Ok(build) = validation::text(&ev["installed_build_id"], 512) else {
        return col.bad("evidence_manifest.installed_build_id", "non-empty installed_build_id for check_runner_report");
    };
    if !check_runner_publication_matches(db, (ctx, scope), (r, aid, build)).await? {
        col.stale(path, "check_runner_report_mismatch", json!({"build_id":build,"provenance":"independent_check_runner"}), json!({"attachment_id":aid,"build_id":r["build_id"].as_str()}), "Use an independent check-runner report for the exact installed build.")?;
    }
    Ok(())
}

async fn check_runner_publication_matches(
    db: &mut PgConnection, (ctx, scope): (&SubmitBodyCtx<'_>, AttachmentScope<'_>), (r, aid, build): (&Value, &str, &str),
) -> Result<bool, Fault> {
    let Some(pub_row) = evidence_attachment::original_publication(db, scope, aid, &r["sha256"]).await? else { return Ok(false); };
    let Some(binding) = shared_db::read_binding(db, ctx.project, &pub_row.session).await? else { return Ok(false); };
    if r["build_id"] != build || pub_row.principal != binding.principal || !pub_row.names_build(build) { return Ok(false); }
    Ok(!claim::contributor(db, ctx.project, None, &binding.principal, Some(&pub_row.session), &json!(ctx.contributors)).await?)
}
