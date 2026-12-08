//! 7Ab owner archive entry (parity row 195): a bundle that `checklist move archive`
//! sealed imports only with its owner archive selection as the pinned source
//! statement, into an empty isolated destination, and never reaches the cutover path.

use super::fixture::{Key, Services, Synthetic, file_digest};
use checklist_store_records::importer::{ApprovedBundle, CaptureProof, Error, Importer, Signed};
use serde_json::json;

#[tokio::test]
async fn archive_bundle_imports_only_through_the_archive_entry() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::archived_projection(&services, "exportable-tags");
    let selection = source.selection();
    let target = services.target().await;
    assert_eq!(
        target.open_with_digest(&source, source.manifest).err(),
        Some(Error::Unproved(
            "marker must name the exporter-bound source capture"
        )),
        "the cutover importer must refuse an owner archive bundle"
    );
    let mut changed = Vec::new();
    for key in [
        "selection_id",
        "source_incarnation",
        "source_manifest_sha256",
        "captured_at",
    ] {
        let mut other = selection.clone();
        other[key] = match key {
            "selection_id" | "source_incarnation" => json!(uuid::Uuid::new_v4()),
            "source_manifest_sha256" => json!("0".repeat(64)),
            _ => json!("2001-01-01T00:00:00Z"),
        };
        changed.push(other);
    }
    for (format, version) in [
        ("checklist-source-fence", 1),
        ("checklist-archive-selection", 2),
    ] {
        let mut other = selection.clone();
        other["format"] = json!(format);
        other["version"] = json!(version);
        changed.push(other);
    }
    for other in &changed {
        assert!(target.open_archive(&source, other).is_err(), "{other:?}");
    }

    let importer = target.open_archive(&source, &selection).unwrap();
    let projected = importer.project().await.unwrap();
    assert_eq!(target.mode().await, "read_only");
    assert!(
        target
            .scalar::<bool>("SELECT projected_digest IS NOT NULL FROM checklist.move_import")
            .await
    );
    let verification = Signed {
        statement: target.verification(&source, importer.snapshot(), projected),
        signature: vec![0; 64],
    };
    let approval = Signed {
        statement: target.approval(&verification),
        signature: vec![0; 64],
    };
    assert_eq!(
        source
            .promote(&importer, &Key::new(), &verification, &approval)
            .await,
        Err(Error::Unproved(
            "an owner archive import has no promotion authority"
        ))
    );
    assert_eq!(target.mode().await, "read_only");
    source.verify_source_unchanged();
}

#[tokio::test]
async fn archive_import_needs_an_empty_isolated_destination() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::archived(&services);
    let target = services.target().await;
    target.seed_owner(&Key::new()).await;
    let importer = target.open_archive(&source, &source.selection()).unwrap();
    assert_eq!(
        importer.stage().await,
        Err(Error::Unproved("empty isolated destination"))
    );
}

/// Qualification on an owned copy of a real legacy backup (row 195). It runs only
/// when `CHECKLIST_ARCHIVE_QUALIFICATION` names a folder with `bundle/` (from
/// `checklist move archive`), `capture/manifest.json` and `selection.json`.
#[tokio::test]
async fn archive_bundle_qualification() {
    let Some(root) = std::env::var_os("CHECKLIST_ARCHIVE_QUALIFICATION") else {
        return;
    };
    let Some(services) = Services::load() else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    let selection = root.join("selection.json");
    let bundle = root.join("bundle");
    let target = services.target().await;
    let started = std::time::Instant::now();
    let importer = Importer::open(
        target.pool.clone(),
        target.objects.clone(),
        target.destination,
        ApprovedBundle {
            path: &bundle,
            manifest_digest: file_digest(&bundle.join("manifest.json")),
        },
        CaptureProof {
            manifest: &root.join("capture/manifest.json"),
            fence: &selection,
            approved_fence_digest: file_digest(&selection),
        },
        1 << 40,
    )
    .unwrap();
    let projected = importer.project().await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(target.mode().await, "read_only");
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.projects), (SELECT count(*) FROM checklist.events),
                (SELECT count(*) FROM checklist.move_import_parts)",
    )
    .fetch_one(&target.pool)
    .await
    .unwrap();
    eprintln!(
        "archive qualification: projected {} in {:.1} s; projects, events, parts {counts:?}",
        checklist_store_records::importer::hex(&projected),
        elapsed.as_secs_f64()
    );
}
