use super::*;
use checklist_domain::review_findings::check_inspected_images;
use checklist_store_core::evidence_mismatch::{
    check_assessment_row_fields, check_instruction_coverage, collect_assessment_artifact_ids,
};
use checklist_store_review::{
    evidence_attachment_batch::PrefetchedAttachments,
    helpers::{validate_assessment_shape, validate_cause_task},
};

pub(in crate::review) async fn normalize_checks(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
) -> Result<Vec<Value>> {
    let checks = input(validation::array(args, "checks", 100))?;
    let mut cause_ids = BTreeSet::new();
    for c in checks {
        if !c.is_object() {
            return Err(Fault::code("INVALID_INPUT"));
        }
        if let Some(id) = validate_cause_task(c, work.task)? {
            cause_ids.insert(id);
        }
    }
    let uniq: Vec<&str> = cause_ids.into_iter().collect();
    let causes = tickets::raw_many(db, work.project, &uniq).await?;
    let mut output = Vec::with_capacity(checks.len());
    for c in checks {
        let mut cloned = c.clone();
        if let Some(id) = validate_cause_task(c, work.task)? {
            apply_cause_metadata(&mut cloned, causes.get(id).ok_or(Error::NotFound)?)?;
        }
        output.push(cloned);
    }
    Ok(output)
}

fn apply_cause_metadata(check: &mut Value, other: &Value) -> Result<()> {
    if other["purged"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    (check["cause_task_key"], check["cause_task_title"]) =
        (other["key"].clone(), other["title"].clone());
    Ok(())
}

fn prepare_assessment_contract(
    work: &Review<'_>,
    manifest: &targets::Manifest,
    inp: &AssessmentInput<'_>,
    playtest: bool,
) -> Result<Value> {
    let assessment = &inp.args["review_assessment"];
    let contract = targets::contract(work, manifest, Some(inp.attempt))?;
    validate_assessment_shape(assessment, &manifest.id, &contract["sha256"])?;
    checklist_store_review::playtest::validate_judgments(
        playtest,
        assessment,
        inp.publishing_saved_draft,
    )?;
    Ok(contract)
}

pub(in crate::review) async fn assessment(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    inp: AssessmentInput<'_>,
) -> Result<Value> {
    let playtest = checklist_store_review::playtest::requires_judgments(
        &manifest.details["evidence"],
        inp.verdict,
    );
    let required = inp.verdict == Verdict::Pass || playtest;
    if !required && inp.args.get("review_assessment").is_none() {
        return Ok(Value::Null);
    }
    let contract = prepare_assessment_contract(work, manifest, &inp, playtest)?;
    let assessment = &inp.args["review_assessment"];
    let all_ids = collect_assessment_artifact_ids(assessment, inp.checks);
    let loaded =
        PrefetchedAttachments::load(db, evidence::attachment_scope(work), &all_ids).await?;
    let refs = resolve_references(db, work, manifest, &contract, (required, &loaded), &inp).await?;
    let rubric_state = assess_rubric(db, work, manifest, inp.attempt, &contract, refs).await?;
    if inp.verdict == Verdict::Pass && checklist_store_review::rubric::has_gaps(&rubric_state) {
        return Err(Fault::Rule("REVIEW_EVIDENCE_MISSING", rubric_state));
    }
    assess_sections(work, manifest, assessment, &contract, inp.verdict, &loaded)?;
    let mut result = assessment.clone();
    (result["contract"], result["review_evidence_requirements"]) = (contract, rubric_state);
    Ok(result)
}

async fn resolve_references<'a>(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    contract: &Value,
    (required, loaded): (bool, &PrefetchedAttachments),
    inp: &AssessmentInput<'a>,
) -> Result<&'a [Value]> {
    let assessment = &inp.args["review_assessment"];
    match references(work, manifest, assessment, inp.checks, required, loaded) {
        Ok(refs) => Ok(refs),
        Err(Fault::Rule(code @ ("EVIDENCE_STALE" | "REVIEW_ASSESSMENT_INCOMPLETE"), details))
            if inp.verdict == Verdict::Pass =>
        {
            let raw = input(validation::array(assessment, "evidence_refs", 100))?;
            if let Ok(state) = assess_rubric(db, work, manifest, inp.attempt, contract, raw).await
                && ((code == "EVIDENCE_STALE" && state["ambiguous_reference_count"] != 0)
                    || (code == "REVIEW_ASSESSMENT_INCOMPLETE"
                        && checklist_store_review::rubric::has_gaps(&state)))
            {
                return Err(Fault::Rule("REVIEW_EVIDENCE_MISSING", state));
            }
            Err(Fault::Rule(code, details))
        }
        Err(err) => Err(err),
    }
}

pub(in crate::review) async fn assess_rubric(
    db: &mut PgConnection,
    w: &Review<'_>,
    m: &targets::Manifest,
    a: &attempts::Attempt,
    contract: &Value,
    refs: &[Value],
) -> Result<Value> {
    let scope = checklist_store_review::rubric::RubricScope {
        project: w.project,
        task: w.task,
        write: w.write,
        attempt_id: &a.id,
        actor_issuer: &w.actor.issuer,
        manifest_id: &m.id,
        manifest_details: &m.details,
        contract,
    };
    checklist_store_review::rubric::assess(db, &scope, refs).await
}

pub(in crate::review) async fn inspect_images(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    args: &Value,
    verdict: Verdict,
) -> Result<Vec<Value>> {
    let proposed = input(validation::array(args, "inspected_images", 1_000))?;
    let distinct = input(validation::distinct(proposed, "artifact_id"))?;
    let rows = input(validation::array(
        &manifest.details["evidence"],
        "artifact_refs",
        1_000,
    ))?;
    let ids: Vec<&str> = rows
        .iter()
        .filter_map(|r| r["artifact_id"].as_str())
        .collect();
    let loaded = PrefetchedAttachments::load(db, evidence::attachment_scope(work), &ids).await?;
    check_inspected_images(
        &manifest.id,
        (rows, proposed, &distinct),
        verdict == Verdict::Pass,
        |id, sha| {
            let d = loaded.resolve(id, sha)?.details;
            Ok(d["evidence_class"] == "image"
                || d["content_type"]
                    .as_str()
                    .is_some_and(|m| m.starts_with("image/")))
        },
        Fault::code,
    )
}

pub(in crate::review) struct AssessmentInput<'a> {
    pub attempt: &'a attempts::Attempt,
    pub args: &'a Value,
    pub verdict: Verdict,
    pub checks: &'a [Value],
    pub publishing_saved_draft: bool,
}

fn references<'a>(
    work: &Review<'_>,
    manifest: &targets::Manifest,
    assessment: &'a Value,
    checks: &[Value],
    required: bool,
    loaded: &PrefetchedAttachments,
) -> Result<&'a [Value]> {
    let refs = input(validation::array(assessment, "evidence_refs", 100))?;
    let authored = evidence::selected_refs_loaded(work, manifest, refs, loaded)?;
    if required && !authored {
        return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
    }
    for check in checks {
        let crefs = input(validation::array(check, "evidence_refs", 100))?;
        if !evidence::selected_refs_loaded(work, manifest, crefs, loaded)? {
            return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
        }
    }
    Ok(refs)
}

fn assess_sections(
    work: &Review<'_>,
    manifest: &targets::Manifest,
    assessment: &Value,
    contract: &Value,
    verdict: Verdict,
    loaded: &PrefetchedAttachments,
) -> Result<()> {
    let check_row = |row: &Value| -> Result<()> {
        check_assessment_row_fields(row, verdict).map_err(Fault::code)?;
        let refs = input(validation::array(row, "evidence_refs", 100))?;
        evidence::selected_refs_loaded(work, manifest, refs, loaded).map(|_| ())
    };
    for section in ["acceptance", "project_requirements"] {
        let rows = input(validation::array(assessment, section, 1_000))?;
        let exp = input(validation::distinct(
            input(validation::array(contract, section, 1_000))?,
            "id",
        ))?;
        if input(validation::distinct(rows, "requirement_id"))? != exp {
            return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
        }
        for row in rows {
            check_row(row)?;
        }
    }
    for row in check_instruction_coverage(assessment, contract).map_err(Fault::code)? {
        text(row, "requirement", 16_000)?;
        text(row, "source", 4_000)?;
        check_row(row)?;
    }
    Ok(())
}
