//! 7Ab owner archive entry (parity row 195): a bundle that `checklist move archive`
//! sealed imports only with its owner archive selection as the pinned source
//! statement, into an empty isolated destination, and never reaches the cutover path.

use super::fixture::{Key, Services, Synthetic, file_digest};
use checklist_store_records::importer::{ApprovedBundle, CaptureProof, Error, Importer, Signed};
use serde_json::{Value, json};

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
    for (other, refusal) in changed_selections(&selection) {
        assert_eq!(
            target.open_archive(&source, &other).err(),
            Some(refusal),
            "{other}"
        );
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

const LINEAGE: Error = Error::Unproved("durable source fence lineage");
const CAPTURE: Error = Error::Unproved("marker must name the exporter-bound source capture");
const SELECTION: Error = Error::Invalid("unsupported owner archive selection");

/// Each changed selection and the refusal it must meet.
fn changed_selections(selection: &Value) -> Vec<(Value, Error)> {
    let id = json!(uuid::Uuid::new_v4());
    let nil = json!(uuid::Uuid::nil());
    let sets = [
        ("selection_id", id.clone(), LINEAGE),
        ("source_incarnation", id, LINEAGE),
        ("captured_at", json!("2001-01-01T00:00:00Z"), LINEAGE),
        ("source_manifest_sha256", json!("0".repeat(64)), CAPTURE),
        ("format", json!("checklist-source-fence"), SELECTION),
        ("version", json!(2), SELECTION),
        ("selection_id", nil.clone(), SELECTION),
        ("source_incarnation", nil, SELECTION),
        ("fence_id", selection["selection_id"].clone(), SELECTION),
    ];
    let mut cases: Vec<_> = sets
        .into_iter()
        .map(|(key, value, refusal)| {
            let mut other = selection.clone();
            other[key] = value;
            (other, refusal)
        })
        .collect();
    let mut renamed = selection.clone();
    let named = renamed.as_object_mut().unwrap().remove("selection_id");
    renamed["fence_id"] = named.unwrap();
    cases.push((renamed, SELECTION));
    cases
}

/// An operator-fenced bundle opened with a selection that names the same source
/// values still fails: the selection preimage adds the owner archive source kind.
#[tokio::test]
async fn fenced_bundle_refuses_a_same_source_selection() {
    let Some(services) = Services::load() else {
        return;
    };
    let source = Synthetic::exported(&services);
    let target = services.target().await;
    assert_eq!(
        target
            .open_archive(&source, &source.fence_selection())
            .err(),
        Some(CAPTURE)
    );
    assert!(target.open_with_digest(&source, source.manifest).is_ok());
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
    let (snapshot, stored): (Vec<u8>, Vec<u8>) =
        sqlx::query_as("SELECT source_snapshot,projected_digest FROM checklist.move_import")
            .fetch_one(&target.pool)
            .await
            .unwrap();
    assert_eq!(
        (&snapshot[..], &stored[..]),
        (&importer.snapshot()[..], &projected[..])
    );
    eprintln!(
        "archive qualification: projected {} in {:.1} s",
        checklist_store_records::importer::hex(&projected),
        elapsed.as_secs_f64()
    );
    assert_qualified_counts(&target, &bundle).await;
}

/// Every bundle part is journaled, every staged event row is projected, and each
/// verified final copy has one object row and one reference with its digest and size.
async fn assert_qualified_counts(target: &super::fixture::Target, bundle: &std::path::Path) {
    let counts = qualification_counts(target).await;
    eprintln!("archive qualification counts: {counts:?}");
    let [parts, events, staged, objects, references, journal, matched] = counts;
    assert_eq!(parts, file_count(bundle), "bundle parts");
    assert_eq!(events, staged, "projected events");
    assert_eq!(
        [objects, references, matched],
        [journal; 3],
        "final objects"
    );
}

/// Parts, events, staged event rows, objects, references, verified final journal
/// entries and object rows that match a verified journal entry.
async fn qualification_counts(target: &super::fixture::Target) -> [i64; 7] {
    let row: (i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.move_import_parts),
                (SELECT count(*) FROM checklist.events),
                (SELECT count(*) FROM checklist.move_import_rows WHERE part='records/events--events.ndjson'),
                (SELECT count(*) FROM checklist.objects),
                (SELECT count(*) FROM checklist.object_references),
                (SELECT count(*) FROM checklist.move_import_objects
                  WHERE verified AND object_key NOT LIKE 'system/%'),
                (SELECT count(*) FROM checklist.objects o JOIN checklist.move_import_objects j
                  ON j.object_key=o.object_key AND j.digest=o.sha256 AND j.bytes=o.size AND j.verified)",
    )
    .fetch_one(&target.pool)
    .await
    .unwrap();
    [row.0, row.1, row.2, row.3, row.4, row.5, row.6]
}

fn file_count(bundle: &std::path::Path) -> i64 {
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(bundle.join("manifest.json")).unwrap()).unwrap();
    manifest["files"]["record_count"].as_i64().unwrap()
}
