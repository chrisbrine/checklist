//! Read-only review evidence-ref, image inspection and findings preflight (CL-660).
use super::{Collector, ReviewBodyCtx, default_next_step};
use crate::{evidence_attachment::{self, AttachmentScope, ReviewerReportScope}, evidence_target::check_decision_ref, helpers, rubric, validation};
use checklist_domain::review::Verdict;
use checklist_store_projects::{Fault, id};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub(super) async fn check_refs(
    db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, m: &Value, raw: Option<&Value>, (path, finding_req): (&str, Option<bool>), col: &mut Collector,
) -> Result<bool, Fault> {
    let Some(rows) = parse_ref_rows(raw, path, col)? else { return Ok(false); };
    if rows.is_empty() {
        if finding_req == Some(true) {
            col.stale(path, "finding_refs_missing", json!({"manifest_id":m["id"],"minimum_refs":1}), json!({"refs":0}), "Cite evidence from the current review target.")?;
        }
        return Ok(false);
    }
    let (scope, mut owned) = (AttachmentScope { project: ctx.project, task: ctx.task.unwrap_or_default(), write: false }, false);
    for (i, r) in rows.iter().enumerate() {
        owned |= check_one_ref(db, (ctx, scope, finding_req.is_some()), m, (r, &format!("{path}[{i}]")), col).await?;
    }
    Ok(owned)
}

fn parse_ref_rows<'a>(raw: Option<&'a Value>, path: &str, col: &mut Collector) -> Result<Option<&'a [Value]>, Fault> {
    match raw.and_then(Value::as_array) {
        Some(r) if r.len() <= 100 => Ok(Some(r.as_slice())),
        None => Ok(Some(&[])),
        _ => { col.code(path, "INVALID_INPUT")?; Ok(None) }
    }
}

async fn check_one_ref(
    db: &mut PgConnection, (ctx, scope, finding): (&ReviewBodyCtx<'_>, AttachmentScope<'_>, bool), m: &Value, (r, rp): (&Value, &str), col: &mut Collector,
) -> Result<bool, Fault> {
    let (mid, ev) = (m["id"].as_str().unwrap_or_default(), &m["evidence"]);
    if r.get("decision_sha256").is_some() { col.err(rp, check_decision_ref(ev, mid, r))?; return Ok(false); }
    if r.get("source_capture_id").is_some() { col.err(rp, rubric::check_source_ref(ev, r))?; return Ok(false); }
    if finding { return check_finding_art_item(db, (ctx, scope), (m, mid), (r, rp), col).await; }
    check_assessment_art_item(db, (ctx, scope), (r, rp), col).await
}

async fn check_finding_art_item(
    db: &mut PgConnection, (ctx, scope): (&ReviewBodyCtx<'_>, AttachmentScope<'_>), (m, mid): (&Value, &str), (r, rp): (&Value, &str), col: &mut Collector,
) -> Result<bool, Fault> {
    let (arts, aid) = (validation::array(&m["evidence"], "artifact_refs", 1_000).unwrap_or(&[]), r.as_str().or_else(|| r["artifact_id"].as_str()));
    let check = ReviewerReportScope { scope, manifest: mid, principal: &ctx.actor.principal, session: &ctx.actor.issuer };
    let Some(art) = arts.iter().find(|a| a["artifact_id"].as_str() == aid) else {
        col.err(rp, evidence_attachment::reviewer_report_ref(db, check, r).await)?;
        return Ok(false);
    };
    if r.get("sha256").is_some_and(|h| art["sha256"] != *h) {
        col.stale(rp, "digest_mismatch", json!({"artifact_id":art["artifact_id"],"sha256":art["sha256"]}), json!({"sha256":r["sha256"]}), "Use the artifact ID and digest from the current review target.")?;
    }
    Ok(false)
}

async fn check_assessment_art_item(
    db: &mut PgConnection, (ctx, scope): (&ReviewBodyCtx<'_>, AttachmentScope<'_>), (r, rp): (&Value, &str), col: &mut Collector,
) -> Result<bool, Fault> {
    if col.err(rp, helpers::check_ref_object(r))?.is_none() { return Ok(false); }
    let Some(aid) = col.err(rp, helpers::text_field(r, "artifact_id", 512))? else { return Ok(false); };
    Ok(col.err(rp, evidence_attachment::attachment(db, scope, aid, &r["sha256"]).await)?.is_some_and(|a| a.details["author"] == ctx.actor.principal && a.details["author_session_id"] == ctx.actor.issuer))
}

fn is_img(d: &Value) -> bool { d["evidence_class"] == "image" || d["content_type"].as_str().is_some_and(|t| t.starts_with("image/")) }

pub(super) async fn check_images(db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, (payload, m): (&Value, &Value), verdict: Option<Verdict>, col: &mut Collector) -> Result<(), Fault> {
    let before = col.error_count();
    let Some((prop, dist)) = parse_inspected_images(payload, col)? else { col.check("inspected_images", false, None); return Ok(()); };
    let imgs = collect_manifest_images(db, ctx, m, prop, col).await?;
    if !dist.is_subset(&imgs) { col.code("inspected_images", "REVIEW_TARGET_MISMATCH")?; }
    if verdict == Some(Verdict::Pass) && dist != imgs { record_missing_images(&imgs, &dist, col); }
    col.check("inspected_images", col.error_count() == before, None);
    Ok(())
}

type ParsedImages<'a> = (&'a [Value], BTreeSet<&'a str>);

fn parse_inspected_images<'a>(payload: &'a Value, col: &mut Collector) -> Result<Option<ParsedImages<'a>>, Fault> {
    let Some(prop) = col.err("inspected_images", validation::array(payload, "inspected_images", 1_000).map_err(Fault::code))? else { return Ok(None); };
    let Some(dist) = col.err("inspected_images", validation::distinct(prop, "artifact_id").map_err(Fault::code))? else { return Ok(None); };
    Ok(Some((prop, dist)))
}

async fn collect_manifest_images<'a>(db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, m: &'a Value, prop: &[Value], col: &mut Collector) -> Result<BTreeSet<&'a str>, Fault> {
    let (mid, scope, mut imgs) = (m["id"].as_str().unwrap_or_default(), AttachmentScope { project: ctx.project, task: ctx.task.unwrap_or_default(), write: false }, BTreeSet::new());
    for r in validation::array(&m["evidence"], "artifact_refs", 1_000).unwrap_or(&[]) {
        let Some(aid) = r["artifact_id"].as_str() else { continue };
        if evidence_attachment::attachment(db, scope, aid, &r["sha256"]).await.ok().is_none_or(|a| !is_img(&a.details)) { continue; }
        imgs.insert(aid);
        if prop.iter().find(|x| x["artifact_id"] == aid).is_some_and(|x| x["sha256"] != r["sha256"] || x["target_manifest_id"] != mid) {
            col.code("inspected_images", "REVIEW_TARGET_MISMATCH")?;
        }
    }
    Ok(imgs)
}

fn record_missing_images(imgs: &BTreeSet<&str>, dist: &BTreeSet<&str>, col: &mut Collector) {
    let miss: Vec<_> = imgs.difference(dist).map(|id| json!({"artifact_id": id})).collect();
    miss.iter().cloned().for_each(|m| col.add_missing(m));
    col.push("inspected_images", "error", "IMAGE_INSPECTION_REQUIRED", "All manifest images must be inspected before recording pass.", json!({"missing_evidence": miss, "next_step": default_next_step("IMAGE_INSPECTION_REQUIRED", &json!({}))}));
}

pub(super) async fn check_findings(db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, payload: &Value, verdict: Option<Verdict>, col: &mut Collector) -> Result<(), Fault> {
    let before = col.error_count();
    let (prop, res) = parse_findings_arrays(payload, col)?;
    let (existing, m, mut resolved) = (ctx.review_ctx.and_then(|c| c["findings"].as_array()), ctx.review_ctx.map(|c| &c["target_manifest"]), BTreeSet::new());
    for (i, r) in res.iter().enumerate() { check_resolution(db, ctx, (m, existing), (i, r), &mut resolved, col).await?; }
    for (i, r) in prop.iter().enumerate() { check_finding(db, ctx, (m, existing), (i, r, verdict), col).await?; }
    finalize_findings_check(ctx, existing, res, verdict, &resolved, col)?;
    col.check("findings_readonly", col.error_count() == before, None);
    Ok(())
}

fn parse_findings_arrays<'a>(payload: &'a Value, col: &mut Collector) -> Result<(&'a [Value], &'a [Value]), Fault> {
    let prop = col.err("findings", validation::array(payload, "findings", 100).map_err(Fault::code))?.unwrap_or(&[]);
    let res = col.err("finding_resolutions", validation::array(payload, "finding_resolutions", 100).map_err(Fault::code))?.unwrap_or(&[]);
    if validation::distinct(prop, "client_ref").is_err() { col.bad("findings[].client_ref", "distinct non-empty strings")?; }
    if validation::distinct(res, "finding_id").is_err() { col.bad("finding_resolutions[].finding_id", "distinct finding IDs")?; }
    Ok((prop, res))
}

fn finalize_findings_check(ctx: &ReviewBodyCtx<'_>, existing: Option<&Vec<Value>>, res: &[Value], verdict: Option<Verdict>, resolved: &BTreeSet<String>, col: &mut Collector) -> Result<(), Fault> {
    if verdict == Some(Verdict::Pass) && let (Some(rows), Some(g)) = (existing, ctx.gate) && has_unresolved_open_finding(rows, g, resolved) {
        col.code("finding_resolutions", "FINDINGS_UNRESOLVED")?;
    }
    if existing.is_none() && (!res.is_empty() || verdict == Some(Verdict::Pass)) {
        col.unavailable("findings_target_check", "Existing ticket findings unavailable without target review context");
    }
    Ok(())
}

fn has_unresolved_open_finding(rows: &[Value], gate: &str, resolved: &BTreeSet<String>) -> bool {
    rows.iter().any(|f| f["gate"] == gate && f["state"] == "open" && f["severity"] != "advice" && f["id"].as_str().is_none_or(|id| !resolved.contains(id)))
}

async fn check_resolution(
    db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, (m, existing): (Option<&Value>, Option<&Vec<Value>>), (i, r): (usize, &Value), resolved: &mut BTreeSet<String>, col: &mut Collector,
) -> Result<(), Fault> {
    let p = format!("finding_resolutions[{i}]");
    check_resolution_target(ctx, existing, &p, r, resolved, col)?;
    if let Some(d) = col.err(&format!("{p}.disposition"), helpers::text_field(r, "disposition", 30))? && !matches!(d, "resolved" | "rejected") {
        col.code(&format!("{p}.disposition"), "HUMAN_CHANNEL_REQUIRED")?;
    }
    col.err(&format!("{p}.reason"), helpers::text_field(r, "reason", 8_000))?;
    if let Some(m) = m { check_refs(db, ctx, m, r.get("evidence_refs"), (&format!("{p}.evidence_refs"), Some(true)), col).await?; }
    Ok(())
}

fn check_resolution_target(ctx: &ReviewBodyCtx<'_>, existing: Option<&Vec<Value>>, p: &str, r: &Value, resolved: &mut BTreeSet<String>, col: &mut Collector) -> Result<(), Fault> {
    let Some(fid) = col.err(&format!("{p}.finding_id"), id(&r["finding_id"]))? else { return Ok(()); };
    let Some(rows) = existing else { return Ok(()); };
    let open_in_gate = rows.iter().find(|f| f["id"] == fid).is_some_and(|f| ctx.gate.is_none_or(|g| f["gate"] == g) && f["state"] == "open");
    if open_in_gate { resolved.insert(fid.to_owned()); } else { col.code(p, "FINDINGS_UNRESOLVED")?; }
    Ok(())
}

async fn check_finding(
    db: &mut PgConnection, ctx: &ReviewBodyCtx<'_>, (m, existing): (Option<&Value>, Option<&Vec<Value>>), (i, r, verdict): (usize, &Value, Option<Verdict>), col: &mut Collector,
) -> Result<(), Fault> {
    let p = format!("findings[{i}]");
    let sev = parse_finding_severity(r, &p, col)?;
    if verdict == Some(Verdict::Pass) && sev == Some("blocking") { col.code(&p, "FINDINGS_UNRESOLVED")?; }
    check_finding_fields(r, existing, &p, col)?;
    if let Some(m) = m { check_refs(db, ctx, m, r.get("evidence_refs"), (&format!("{p}.evidence_refs"), Some(false)), col).await?; }
    Ok(())
}

fn parse_finding_severity(r: &Value, path: &str, col: &mut Collector) -> Result<Option<&'static str>, Fault> {
    match r.get("severity").and_then(Value::as_str) {
        Some("advice") => Ok(Some("advice")),
        Some("blocking" | "critical" | "high" | "normal" | "low" | "info" | "blocker" | "major" | "minor") => Ok(Some("blocking")),
        None if r.get("severity").is_none() => Ok(Some("blocking")),
        _ => { col.bad(&format!("{path}.severity"), "blocking, advice or legacy blocking severity")?; Ok(None) }
    }
}

fn check_finding_fields(r: &Value, existing: Option<&Vec<Value>>, p: &str, col: &mut Collector) -> Result<(), Fault> {
    col.err(&format!("{p}.client_ref"), helpers::text_field(r, "client_ref", 512))?;
    col.err(&format!("{p}.description"), helpers::text_field(r, "description", 16_000))?;
    if let (Some(e), Some(rows)) = (r.get("same_cause_as"), existing) && id(e).ok().is_none_or(|eid| !rows.iter().any(|f| f["id"] == eid)) {
        col.code(&format!("{p}.same_cause_as"), "REVIEW_TARGET_MISMATCH")?;
    }
    Ok(())
}
