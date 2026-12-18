mod move_verify {
    pub(crate) mod destination;
    pub(crate) mod fixture;
    mod transport;
}

use move_verify::fixture::run;

#[test]
fn immutable_capture_and_legacy_inventory() {
    run("test_verify.CaptureTests");
}

#[test]
fn sealed_rows_and_independent_projection() {
    run("test_verify.ProjectionTests");
    run("test_operation_projection.OperationProjection");
    run("test_epic_sources.EpicSources");
}

#[test]
fn sealed_object_reference_routes() {
    run("test_object_references.ObjectReferences");
}

#[test]
fn promotion_and_rehearsal_boundaries() {
    run("test_verify.IdentityTests");
    for case in [
        "test_forward_move",
        "test_move_boundaries",
        "test_promotion_delta",
        "test_source_files",
    ] {
        run(case);
    }
}

#[test]
fn source_refusals_are_reported_before_destination_writes() {
    run("test_source_preflight.SourcePreflight");
    run("test_move_size_limits.MoveSizeLimits");
    run("test_import_preflight_routes.ImportPreflightRoutes");
}

#[test]
fn generated_comparison_and_schema_matrices() {
    for case in ["ExactValues", "DerivedDefinitions"] {
        run(&format!("test_structural.{case}"));
    }
}

#[tokio::test]
async fn destination_derived_definitions_and_media_members_are_exact() {
    move_verify::destination::run_destination(
        "test_destination.Destination.test_derived_definitions_and_media_members",
        "exportable-kept-pages",
    )
    .await;
}

#[tokio::test]
async fn destination_bytes_and_projection_match() {
    move_verify::destination::run_destination(
        "test_destination.Destination.test_exact_receipt",
        "exportable",
    )
    .await;
}

#[tokio::test]
async fn destination_row_mutation_is_refused() {
    move_verify::destination::run_destination(
        "test_destination.Destination.test_postgres_row_mutation",
        "exportable",
    )
    .await;
}

#[tokio::test]
async fn destination_graph_and_grants_are_rechecked_before_promotion() {
    move_verify::destination::run_destination(
        "test_destination.Destination.test_pre_promotion_graph_reads_actual_rows_and_grants",
        "exportable",
    )
    .await;
}

#[tokio::test]
async fn importer_created_partitions_match_deployment_defaults() {
    move_verify::destination::run_destination(
        "test_destination.Destination.test_imported_partition_uses_pinned_table_defaults",
        "exportable-event-defaults",
    )
    .await;
}

#[tokio::test]
async fn destination_journal_mutation_is_refused() {
    move_verify::destination::run_destination(
        "test_destination.Destination.test_postgres_journal_mutation",
        "exportable",
    )
    .await;
}

#[tokio::test]
async fn destination_same_size_object_mutation_is_refused() {
    move_verify::destination::run_destination(
        "test_destination.Destination.test_garage_digest_mutation",
        "exportable",
    )
    .await;
}

#[tokio::test]
async fn destination_typed_storage_and_replay_mutations_are_refused() {
    move_verify::destination::run_destination(
        "test_destination.Destination.test_typed_sort_order_object_fences_and_replay_deadline",
        "exportable-tags",
    )
    .await;
}

#[tokio::test]
async fn destination_epic_reference_proof_mutation_is_refused() {
    move_verify::destination::run_destination(
        "test_destination.Destination.test_epic_reference_proof_mutation",
        "exportable",
    )
    .await;
}

#[tokio::test]
async fn destination_received_rows_and_receipts_are_exact() {
    move_verify::destination::run_destination(
        "test_destination.Destination.test_agents_received_exact_receipts",
        "exportable-received",
    )
    .await;
}

#[tokio::test]
async fn destination_rejects_cross_schema_partition() {
    move_verify::destination::run_destination(
        "test_destination.Destination.test_foreign_schema_attached_partition",
        "exportable",
    )
    .await;
}
