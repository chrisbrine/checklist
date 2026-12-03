use super::*;
use checklist_store_core::Lane;
use engine::Fault;

pub struct PrepareInput<'a> {
    pub context: ExecutionContext<'a>,
    pub input: &'a OperationInput<'a>,
    pub objects: Option<&'a engine::MediaObjects>,
    #[cfg(feature = "media-intake-test-support")]
    pub test_verifier: Option<&'a dyn engine::FileVerifier>,
}

pub async fn prepare_selected(
    request: PrepareInput<'_>,
) -> Result<Option<PreparedSelection>, Fault> {
    let PrepareInput {
        context,
        input,
        objects,
        #[cfg(feature = "media-intake-test-support")]
        test_verifier,
    } = request;
    if !engine::selected_files(input.method, input.args)? {
        return Ok(None);
    }
    let project = input.scope.project().ok_or(Error::InvalidInput)?;
    let (mut db, _) = context.primary.begin(Lane::Snapshot).await?;
    let observed = scope(&mut db, input.caller, project).await?;
    if observed != input.scope {
        return Err(Fault::rule("MEDIA_CONTEXT_CHANGED"));
    }
    let auth = context.binding(input.caller, observed, input.proof)?;
    if auth.owner != input.proof.is_some() {
        return Err(Error::Unauthorized.into());
    }
    let mut rows = engine::inspect_selection(&mut db, project, input.args, &auth).await?;
    db.commit().await?;
    #[cfg(feature = "media-intake-test-support")]
    if let Some(verifier) = test_verifier {
        rows.classify_for_test(verifier).await?;
    } else {
        classify_selection(objects, &mut rows).await?;
    }
    #[cfg(not(feature = "media-intake-test-support"))]
    classify_selection(objects, &mut rows).await?;
    Ok(Some(PreparedSelection {
        command: input.command_id.into(),
        binding: auth.binding,
        intent: checklist_store_admission::CommandDigest::from_normalized(
            input.method.name(),
            Some(project),
            input.args,
        )?,
        rows,
    }))
}

async fn classify_selection(
    objects: Option<&engine::MediaObjects>,
    rows: &mut SelectionRows,
) -> Result<(), Fault> {
    let objects = objects.ok_or_else(|| Fault::rule("OBJECT_STORE_UNAVAILABLE"))?;
    objects.classify_selection(rows).await
}
