use super::{
    AttachmentScope, Fault, PgConnection, Result, Review, Value, attempts, evidence_attachment,
    invalid, json, text_at,
};

pub(super) async fn verify(
    db: &mut PgConnection,
    work: &Review<'_>,
    evidence: &Value,
    id: &str,
    reference: &Value,
    contributors: &[Value],
) -> Result<()> {
    let build = text_at(
        &evidence["installed_build_id"],
        "evidence_manifest.installed_build_id",
        512,
    )
    .map_err(invalid)?;
    let unavailable = || report_mismatch(id, build, reference, "reporter_binding_unavailable");
    let scope = AttachmentScope {
        project: work.project,
        task: work.task,
        write: work.write,
    };
    let publication =
        evidence_attachment::original_publication(db, scope, id, &reference["sha256"])
            .await?
            .ok_or_else(unavailable)?;
    let session = publication.session.as_str();
    let binding = attempts::binding(db, work.project, session)
        .await?
        .ok_or_else(unavailable)?;
    if reference["build_id"] != build
        || publication.principal != binding.principal
        || !publication
            .description
            .as_deref()
            .is_some_and(|description| description.contains(build))
        || attempts::contributor(
            db,
            work.project,
            None,
            &binding.principal,
            Some(session),
            &json!(contributors),
        )
        .await?
    {
        return Err(report_mismatch(
            id,
            build,
            reference,
            "build_or_provenance_not_matched",
        ));
    }
    Ok(())
}

fn report_mismatch(id: &str, build: &str, reference: &Value, state: &str) -> Fault {
    Fault::stale_evidence(
        "check_runner_report_mismatch",
        json!({"build_id":build,"provenance":"independent_check_runner"}),
        json!({"attachment_id":id,"build_id":reference["build_id"].as_str(),"state":state}),
        "Use an independent check-runner report for the exact installed build.",
    )
}
