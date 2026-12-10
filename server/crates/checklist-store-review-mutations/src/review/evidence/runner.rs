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
            .is_some_and(|description| names_build(description, build))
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

fn names_build(description: &str, build: &str) -> bool {
    description.match_indices(build).any(|(start, named)| {
        identifier_boundary(description[..start].chars().rev())
            && identifier_boundary(description[start + named.len()..].chars())
    })
}

fn identifier_boundary(mut adjacent: impl Iterator<Item = char>) -> bool {
    match adjacent.next() {
        Some(character) if identifier_character(character) => false,
        Some('.' | ':' | '/') => adjacent
            .find(|character| !matches!(character, '.' | ':' | '/'))
            .is_none_or(|character| !identifier_character(character)),
        _ => true,
    }
}

fn identifier_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '-' | '_' | '+')
}

fn report_mismatch(id: &str, build: &str, reference: &Value, state: &str) -> Fault {
    Fault::stale_evidence(
        "check_runner_report_mismatch",
        json!({"build_id":build,"provenance":"independent_check_runner"}),
        json!({"attachment_id":id,"build_id":reference["build_id"].as_str(),"state":state}),
        "Use an independent check-runner report for the exact installed build.",
    )
}

#[cfg(test)]
mod tests {
    use super::names_build;

    #[test]
    fn only_complete_build_identifiers_qualify() {
        for description in [
            "Build v1.2. Verified.",
            "[v1.2]",
            "v1.2",
            "Build: v1.2, passed",
            "v1.2... passed",
        ] {
            assert!(names_build(description, "v1.2"), "{description}");
        }
        for description in [
            "Build v1.20",
            "Build v1.2.3",
            "pre-v1.2",
            "v1.2_release",
            "v1.2/other",
            "v1.2+build.4",
            "v1.2..next",
            "prefix::v1.2",
        ] {
            assert!(!names_build(description, "v1.2"), "{description}");
        }
    }
}
