use super::*;
use checklist_store_review::evidence_target;

pub(in crate::review) async fn check_target(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
) -> Result<()> {
    let evidence = &manifest.details["evidence"];
    let artifacts = evidence_target::validate(&manifest.id, &manifest.digest, evidence)?;
    if evidence["kind"] == "source" {
        check_source(db, work, manifest, &evidence["source_capture"]).await?;
    }
    refs(db, work, artifacts).await?;
    let map = input(array(evidence, "acceptance_evidence", 1_000))?;
    acceptance_attachments(db, work, map).await?;
    Ok(())
}

async fn check_source(
    db: &mut PgConnection,
    work: &Review<'_>,
    manifest: &targets::Manifest,
    source: &Value,
) -> Result<()> {
    let capture = text(source, "capture_id", 512)?;
    let attempt = manifest
        .attempt
        .as_deref()
        .ok_or_else(|| evidence_target::invalid_target(&manifest.id, "attempt_missing"))?;
    let current = capture_record(db, work, attempt, capture).await?;
    if current != *source {
        return Err(Fault::stale_evidence(
            "capture_record_changed",
            json!({"capture_id":capture,"record_sha256":Digest::canonical(source).ok()}),
            json!({"record_sha256":Digest::canonical(&current).ok()}),
            "Request a review of a fresh immutable submission.",
        ));
    }
    Ok(())
}
