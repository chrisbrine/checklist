//! Stable findings, explicit dispositions and attributed severity history.

use super::evidence::attachment_scope;
use super::validation::distinct;
use super::{Result, Review, attempts, targets::Manifest, text};
use checklist_domain::review::Verdict;
use checklist_store_core::evidence_mismatch::collect_finding_artifact_ids;
use checklist_store_projects::{Fault, id, new_id, revision};
use checklist_store_review::evidence_attachment::ReviewerReportScope;
use checklist_store_review::evidence_attachment_batch::PrefetchedAttachments;
use checklist_store_review::helpers as rh;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap};

macro_rules! binds { ($q:expr, $($v:expr),+ $(,)?) => { $q$(.bind($v))+ }; }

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
        let m = (
            &self.id[..],
            &self.task[..],
            &self.gate[..],
            &self.severity[..],
            &self.state[..],
            self.revision,
        );
        rh::finding_view_json(&self.details, m)
    }
}

pub(super) async fn load(db: &mut PgConnection, p: &str, finding: &str) -> Result<Finding> {
    load_many(db, p, &[finding])
        .await?
        .remove(finding)
        .ok_or_else(|| Fault::code("NOT_FOUND"))
}

async fn load_many(
    db: &mut PgConnection,
    p: &str,
    ids: &[&str],
) -> Result<HashMap<String, Finding>> {
    let uniq: Vec<&str> = BTreeSet::from_iter(ids.iter().copied())
        .into_iter()
        .collect();
    if uniq.is_empty() {
        return Ok(HashMap::new());
    }
    let q = sqlx::query_as::<_, Finding>(include_str!("findings/load_many.sql"));
    let rows = binds!(q, p, &uniq).fetch_all(db).await?;
    Ok(rows.into_iter().map(|f| (f.id.clone(), f)).collect())
}

pub(super) async fn list(db: &mut PgConnection, work: &Review<'_>) -> Result<Vec<Value>> {
    let q = sqlx::query_as::<_, Finding>(
        "SELECT id::text,task_id::text AS task,gate,severity,state,revision::bigint,details FROM checklist.findings
         WHERE project_id=$1 AND task_id=$2 ORDER BY created_at,id LIMIT 500",
    );
    let rows = binds!(q, work.project, work.task).fetch_all(db).await?;
    Ok(rows.iter().map(Finding::view).collect())
}

pub(super) async fn blockers(
    db: &mut PgConnection,
    w: &Review<'_>,
    gate: Option<&str>,
) -> Result<bool> {
    let q = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.findings WHERE project_id=$1 AND task_id=$2
           AND ($3::text IS NULL OR gate=$3) AND state='open' AND severity<>'advice')",
    );
    Ok(binds!(q, w.project, w.task, gate).fetch_one(db).await?)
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
    let prop = super::array_field(args, "findings", 100)?;
    let res = super::array_field(args, "finding_resolutions", 100)?;
    let bad = |f, e| Fault::Rule("INVALID_INPUT", json!({"field": f, "expected": e}));
    distinct(prop, "client_ref")
        .map_err(|_| bad("findings[].client_ref", "distinct non-empty strings"))?;
    distinct(res, "finding_id")
        .map_err(|_| bad("finding_resolutions[].finding_id", "distinct finding IDs"))?;
    let mut fids: Vec<&str> = res
        .iter()
        .filter_map(|r| r["finding_id"].as_str())
        .collect();
    fids.extend(
        prop.iter()
            .filter_map(|r| r.get("same_cause_as").and_then(Value::as_str)),
    );
    let findings = load_many(db, work.project, &fids).await?;
    let att_ids = collect_finding_artifact_ids(&target.manifest.details["evidence"], res, prop);
    let loaded = PrefetchedAttachments::load(db, attachment_scope(work), &att_ids).await?;
    let scope = ReviewerReportScope {
        scope: attachment_scope(work),
        manifest: &target.manifest.id,
        principal: &work.actor.principal,
        session: &work.actor.issuer,
    };
    let resolved = apply_resolutions(db, work, &target, scope, (res, &findings, &loaded)).await?;
    let p_in = (prop, &findings, &loaded);
    let created = apply_proposed(db, work, &target, (verdict, scope), p_in).await?;
    if verdict == Verdict::Pass && blockers(db, work, Some(target.gate)).await? {
        return Err(Fault::code("FINDINGS_UNRESOLVED"));
    }
    Ok((created, resolved))
}

async fn apply_resolutions(
    db: &mut PgConnection,
    w: &Review<'_>,
    t: &FindingTarget<'_>,
    scope: ReviewerReportScope<'_>,
    (resolutions, findings, loaded): (&[Value], &HashMap<String, Finding>, &PrefetchedAttachments),
) -> Result<Vec<Value>> {
    if resolutions.is_empty() {
        return Ok(Vec::new());
    }
    let (mut rids, mut fids, mut disps, mut det) = (vec![], vec![], vec![], vec![]);
    let act = (&w.actor.principal[..], &w.actor.issuer[..]);
    for row in resolutions {
        let f = findings
            .get(id(&row["finding_id"])?)
            .ok_or_else(|| Fault::code("NOT_FOUND"))?;
        if f.task != w.task || f.gate != t.gate || f.state != "open" {
            return Err(Fault::code("FINDINGS_UNRESOLVED"));
        }
        let ctx = (
            &f.id[..],
            t.review,
            &t.manifest.id[..],
            &t.manifest.details["evidence"],
        );
        let (rid, disp, d) = rh::prepare_finding_resolution(row, ctx, act, (scope, loaded))?;
        rids.push(rid);
        fids.push(f.id.as_str());
        disps.push(disp);
        det.push(d);
    }
    let mans = vec![Some(t.manifest.id.as_str()); rids.len()];
    write_dispositions(db, w, &rids, &fids, (&disps, &mans, &det)).await?;
    Ok(det)
}

async fn write_dispositions(
    db: &mut PgConnection,
    w: &Review<'_>,
    rids: &[String],
    fids: &[&str],
    (disps, mans, det): (&[&str], &[Option<&str>], &[Value]),
) -> Result<()> {
    let q = sqlx::query(include_str!("findings/insert_resolutions.sql"));
    let q = binds!(q, w.project, w.task, &w.actor.principal, rids);
    binds!(q, fids, disps, det).execute(&mut *db).await?;
    let q = sqlx::query(include_str!("findings/resolve_findings.sql"));
    binds!(q, w.project, w.task, fids, disps, rids, mans)
        .execute(db)
        .await?;
    Ok(())
}

fn resolve_cause(
    row: &Value,
    task: &str,
    fid: &str,
    findings: &HashMap<String, Finding>,
) -> Result<String> {
    let Some(e) = row.get("same_cause_as") else {
        return Ok(fid.to_owned());
    };
    let prev = findings
        .get(id(e)?)
        .ok_or_else(|| Fault::code("NOT_FOUND"))?;
    if prev.task != task {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    Ok(prev.details["cause_id"]
        .as_str()
        .unwrap_or(&prev.id)
        .to_owned())
}

async fn apply_proposed(
    db: &mut PgConnection,
    w: &Review<'_>,
    t: &FindingTarget<'_>,
    (verdict, scope): (Verdict, ReviewerReportScope<'_>),
    (proposed, findings, loaded): (&[Value], &HashMap<String, Finding>, &PrefetchedAttachments),
) -> Result<Vec<Value>> {
    if proposed.is_empty() {
        return Ok(Vec::new());
    }
    let (mut ids, mut sevs, mut det) = (vec![], vec![], vec![]);
    let tctx = (
        t.review,
        &t.manifest.id[..],
        &t.manifest.details["evidence"],
    );
    let act = (&w.actor.principal[..], &w.actor.issuer[..]);
    for row in proposed {
        let fid = new_id();
        let cause = resolve_cause(row, w.task, &fid, findings)?;
        let (sev, d) =
            rh::prepare_proposed_finding(row, (verdict, cause), tctx, act, (scope, loaded))?;
        ids.push(fid);
        sevs.push(sev);
        det.push(d);
    }
    let q = sqlx::query_as::<_, Finding>(include_str!("findings/insert_findings.sql"));
    let rows = binds!(q, w.project, w.task, t.gate, t.review, &ids, &sevs, &det)
        .fetch_all(&mut *db)
        .await?;
    let by_id: HashMap<String, Finding> = rows.into_iter().map(|f| (f.id.clone(), f)).collect();
    ids.iter()
        .map(|i| Ok(by_id.get(i).ok_or_else(|| Fault::code("NOT_FOUND"))?.view()))
        .collect()
}

async fn authorize_severity_edit(db: &mut PgConnection, w: &Review<'_>, f: &Finding) -> Result<()> {
    if w.actor.proof.is_some() || f.details["author"] == w.actor.principal {
        return Ok(());
    }
    let aid = super::attempt_id(&w.ticket).ok_or_else(|| Fault::code("FORBIDDEN"))?;
    let a = attempts::load(db, w.project, aid).await?;
    let ok = a.live_top(&w.claim(), "review").is_ok()
        && a.gate.as_deref() == Some(&f.gate)
        && a.session.as_deref() == Some(&w.actor.issuer)
        && a.generation == Some(w.actor.generation);
    ok.then_some(()).ok_or_else(|| Fault::code("FORBIDDEN"))
}

pub(super) async fn change(
    db: &mut PgConnection,
    w: &mut Review<'_>,
    method: &str,
    args: &Value,
) -> Result<Value> {
    let f = load(db, w.project, id(&args["finding_id"])?).await?;
    revision(args, f.revision)?;
    let reason = text(args, "reason", 8_000)?;
    if method == "finding_waive" {
        if f.state != "open" {
            return Err(Fault::code("FINDINGS_UNRESOLVED"));
        }
        if w.actor.proof.is_none() && w.settings["policy"]["agent_rule_changes"] != "allowed" {
            return Err(Fault::code("POLICY_DENIED"));
        }
        let (rid, a) = (new_id(), &w.actor);
        let p = a.proof.map(|u| u.to_string());
        let d = checklist_domain::review_findings::waiver_details_json(
            (&rid, &f.id, reason),
            (a.origin(), &a.principal, &a.issuer, p),
        );
        let args = (&["waived"][..], &[None][..], std::slice::from_ref(&d));
        write_dispositions(db, w, &[rid], &[f.id.as_str()], args).await?;
        w.event("finding_waived", d.clone())?;
        return Ok(d);
    }
    authorize_severity_edit(db, w, &f).await?;
    let sev = rh::parse_finding_severity(Some(&args["severity"]), "severity")?;
    if sev == f.severity {
        return Ok(f.view());
    }
    let d = json!({"from":f.severity,"to":sev,"reason":reason,"actor":w.actor.principal,"origin":w.actor.origin(),"owner_proof_id":w.actor.proof});
    let q = sqlx::query(
        "UPDATE checklist.findings SET revision=revision+1,severity=$4,
          details=jsonb_set(details,'{severity_history}',COALESCE(details->'severity_history','[]'::jsonb)||jsonb_build_array($5::jsonb),true)
         WHERE project_id=$1 AND task_id=$2 AND id=$3",
    );
    binds!(q, w.project, w.task, &f.id, sev, d)
        .execute(&mut *db)
        .await?;
    w.event(
        "finding_severity_changed",
        json!({"finding_id":f.id,"from":f.severity,"to":sev}),
    )?;
    Ok(load(db, w.project, &f.id).await?.view())
}
