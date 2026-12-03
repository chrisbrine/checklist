use super::*;

pub(in crate::review) async fn normalize_checks(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
) -> Result<Vec<Value>> {
    let mut output = Vec::new();
    for check in input(validation::array(args, "checks", 100))? {
        let mut check = check.clone();
        if !check.is_object() {
            return Err(Fault::code("INVALID_INPUT"));
        }
        if let Some(id) = cause_task(&check, work.task)? {
            let other = tickets::raw(db, work.project, id).await?;
            if other["purged"] == true {
                return Err(Fault::code("NOT_FOUND"));
            }
            check["cause_task_key"] = other["key"].clone();
            check["cause_task_title"] = other["title"].clone();
        }
        output.push(check);
    }
    Ok(output)
}

pub(in crate::review) async fn assessment(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    assessment_input: AssessmentInput<'_>,
) -> Result<Value> {
    let AssessmentInput {
        attempt,
        args,
        verdict,
        checks,
    } = assessment_input;
    let required = verdict == Verdict::Pass
        || (verdict == Verdict::Reject
            && manifest.details["evidence"]["playtest_bundle"].is_object());
    if !required && args.get("review_assessment").is_none() {
        return Ok(Value::Null);
    }
    let assessment = &args["review_assessment"];
    let contract = targets::contract(work, manifest, Some(attempt))?;
    validate_shape(assessment, manifest, &contract)?;
    let refs = references(db, work, manifest, assessment, checks, required).await?;
    let rubric_state = assess_rubric(db, work, manifest, attempt, &contract, refs).await?;
    if verdict == Verdict::Pass
        && (!rubric_state["missing_evidence_types"]
            .as_array()
            .is_some_and(Vec::is_empty)
            || rubric_state["ambiguous_reference_count"] != 0)
    {
        return Err(Fault::Rule("REVIEW_EVIDENCE_MISSING", rubric_state));
    }
    assess_sections(db, work, manifest, assessment, &contract, verdict).await?;
    let mut result = assessment.clone();
    result["contract"] = contract;
    result["review_evidence_requirements"] = rubric_state;
    Ok(result)
}

async fn assess_row(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    row: &Value,
    verdict: Verdict,
) -> Result<()> {
    let result = text(row, "result", 30)?;
    if !matches!(result, "pass" | "fail" | "not_applicable")
        || (verdict == Verdict::Pass && result == "fail")
    {
        return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
    }
    text(row, "rationale", 8_000)?;
    evidence::selected_refs(
        db,
        work,
        manifest,
        input(validation::array(row, "evidence_refs", 100))?,
    )
    .await?;
    Ok(())
}

pub(in crate::review) async fn assess_rubric(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    attempt: &attempts::Attempt,
    contract: &Value,
    refs: &[Value],
) -> Result<Value> {
    let mut coverage = BTreeSet::new();
    let mut ambiguous = 0;
    for reference in refs {
        if reference.get("source_capture_id").is_some() {
            evidence::check_source_ref(manifest, reference)?;
            coverage.insert(String::from("source_capture"));
            continue;
        }
        let row = evidence::attachment(
            db,
            work,
            text(reference, "artifact_id", 512)?,
            &reference["sha256"],
        )
        .await?;
        match row.details["evidence_class"].as_str() {
            Some("reviewer_report")
                if row.details["review_attempt_id"] == attempt.id
                    && row.details["target_manifest_id"] == manifest.id
                    && row.details["author_session_id"] == work.actor.issuer =>
            {
                coverage.insert(String::from("reviewer_report"));
                coverage.insert(String::from("text_record"));
            }
            Some("image" | "text_record")
                if row.details["target_manifest_id"] == manifest.id
                    || manifest.details["evidence"]["artifact_refs"]
                        .as_array()
                        .is_some_and(|rows| rows.iter().any(|r| r == reference)) =>
            {
                if let Some(class) = row.details["evidence_class"].as_str() {
                    coverage.insert(class.to_owned());
                }
            }
            _ => {
                ambiguous += 1;
            }
        }
    }
    let rubric = &contract["review_requirements"]["requirement"];
    let missing: Vec<_> = rubric["required_evidence_types"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|class| !coverage.contains(*class))
        .collect();
    Ok(
        json!({"state":"evaluated","availability_evaluated":true,"missing_evidence_types":missing,
        "ambiguous_reference_count":ambiguous,"covered_evidence_types":coverage}),
    )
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
    let mut images = BTreeSet::new();
    for row in input(validation::array(
        &manifest.details["evidence"],
        "artifact_refs",
        1_000,
    ))? {
        let id = text(row, "artifact_id", 512)?;
        let attachment = evidence::attachment(db, work, id, &row["sha256"]).await?;
        if attachment.details["evidence_class"] == "image"
            || attachment.details["content_type"]
                .as_str()
                .is_some_and(|mime| mime.starts_with("image/"))
        {
            images.insert(id);
            if let Some(inspection) = proposed.iter().find(|r| r["artifact_id"] == id)
                && (inspection["sha256"] != row["sha256"]
                    || inspection["target_manifest_id"] != manifest.id)
            {
                return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
            }
        }
    }
    if !distinct.is_subset(&images) {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    if verdict == Verdict::Pass && distinct != images {
        return Err(Fault::code("IMAGE_INSPECTION_REQUIRED"));
    }
    Ok(proposed.to_vec())
}

fn cause_task<'a>(check: &'a Value, task: &str) -> Result<Option<&'a str>> {
    let Some(cause) = check.get("failure_cause") else {
        if check.get("cause_task_id").is_some() {
            return Err(Fault::code("INVALID_INPUT"));
        }
        return Ok(None);
    };
    if !matches!(check["result"].as_str(), Some("fail" | "failed")) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    match cause.as_str() {
        Some("defect" | "environment") if check.get("cause_task_id").is_none() => Ok(None),
        Some("other_ticket") => {
            let id = id(&check["cause_task_id"])?;
            if id == task {
                return Err(Fault::code("INVALID_INPUT"));
            }
            Ok(Some(id))
        }
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

pub(in crate::review) struct AssessmentInput<'a> {
    pub attempt: &'a attempts::Attempt,
    pub args: &'a Value,
    pub verdict: Verdict,
    pub checks: &'a [Value],
}
fn validate_shape(
    assessment: &Value,
    manifest: &targets::Manifest,
    contract: &Value,
) -> Result<()> {
    if assessment["target_manifest_id"] != manifest.id
        || assessment["contract_sha256"] != contract["sha256"]
    {
        return Err(Fault::code("REVIEW_ASSESSMENT_REQUIRED"));
    }
    let fields = [
        "target_manifest_id",
        "contract_sha256",
        "acceptance",
        "project_requirements",
        "evidence_refs",
        "instruction_coverage",
        "all_applicable_project_requirements_assessed",
        "additional_requirements",
    ];
    if assessment.as_object().is_none_or(|input| {
        input.len() != fields.len() || !fields.iter().all(|key| input.contains_key(*key))
    }) {
        return Err(Fault::code("INVALID_INPUT"));
    }

    Ok(())
}
async fn references<'a>(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    assessment: &'a Value,
    checks: &[Value],
    required: bool,
) -> Result<&'a [Value]> {
    let refs = input(validation::array(assessment, "evidence_refs", 100))?;
    let owned = evidence::selected_refs(db, work, manifest, refs).await?;
    if required && !owned {
        return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
    }
    for check in checks {
        if !evidence::selected_refs(
            db,
            work,
            manifest,
            input(validation::array(check, "evidence_refs", 100))?,
        )
        .await?
        {
            return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
        }
    }

    Ok(refs)
}
async fn assess_sections(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    assessment: &Value,
    contract: &Value,
    verdict: Verdict,
) -> Result<()> {
    for section in ["acceptance", "project_requirements"] {
        let rows = input(validation::array(assessment, section, 1_000))?;
        let expected = input(validation::distinct(
            input(validation::array(contract, section, 1_000))?,
            "id",
        ))?;
        if input(validation::distinct(rows, "requirement_id"))? != expected {
            return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
        }
        for row in rows {
            assess_row(db, work, manifest, row, verdict).await?;
        }
    }
    let instructions = input(validation::array(
        contract,
        "project_instruction_refs",
        1_000,
    ))?;
    let coverage = input(validation::array(assessment, "instruction_coverage", 1_000))?;
    let covered: BTreeSet<_> = coverage.iter().map(Value::to_string).collect();
    let expected: BTreeSet<_> = instructions.iter().map(Value::to_string).collect();
    let additional = input(validation::array(
        assessment,
        "additional_requirements",
        100,
    ))?;
    if assessment["all_applicable_project_requirements_assessed"] != true
        || expected != covered
        || coverage.len() != instructions.len()
        || (!instructions.is_empty() && additional.is_empty())
    {
        return Err(Fault::code("REVIEW_ASSESSMENT_INCOMPLETE"));
    }
    for row in additional {
        text(row, "requirement", 16_000)?;
        text(row, "source", 4_000)?;
        assess_row(db, work, manifest, row, verdict).await?;
    }

    Ok(())
}
