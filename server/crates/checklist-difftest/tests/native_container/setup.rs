use super::*;

#[checklist_test_pg::pg_test]
async fn setup_and_enrollment_sync_convert_wildcard_rows_to_physical_workspace() {
    let mut case = Case::new("codex", false, true).await;
    let project = case.http.create_project(&case.fixture).await;
    let mut binding = case.binding.clone();
    binding.workspace_id = "setup-sibling".into();
    binding.root_ref = "setup-sibling-root".into();
    binding.root_fingerprint = Digest::hash(b"setup sibling fixture root");

    let mut db = case.fixture.pool.begin().await.unwrap();
    // The owner-created fixture already has an owner grant. Machine setup adds it
    // after installing the physical workspace.
    sqlx::query("DELETE FROM checklist.project_grants WHERE project_id=$1 AND issuer_id=$2")
        .bind(&project)
        .bind(&case.fixture.owner.issuer_id)
        .execute(&mut *db)
        .await
        .unwrap();
    checklist_store_identity::broker::grant_setup_project(&mut db, MACHINE_ID, &binding, &project)
        .await
        .unwrap();
    db.commit().await.unwrap();
    assert_physical_grants(&case, &project, &binding.workspace_id).await;

    // Model an active session carried forward with an older wildcard row.
    reset_child_scope(&case, &project).await;
    case.reenroll().await;
    assert_physical_grants(&case, &project, &binding.workspace_id).await;

    case.http
        .replace_scope(&case.fixture, MACHINE_ID, &["full"], Some(false))
        .await;
    case.assert_projects(&[PROJECT, &project]).await;
    case.assert_object(&case.root, &project, true).await;
    case.assert_object(&case.child, &project, true).await;
    assert_physical_grants(&case, &project, &binding.workspace_id).await;
    work::claim(&case, &project, &case.root, "setup-work").await;
}

async fn reset_child_scope(case: &Case, project: &str) {
    let mut db = case.fixture.pool.begin().await.unwrap();
    for query in [
        "UPDATE checklist.project_grants SET workspace_id=NULL WHERE project_id=$1 AND issuer_id=$2",
        "UPDATE checklist.session_projects SET workspace_id=NULL WHERE project_id=$1 AND session_id=$2",
    ] {
        sqlx::query(query)
            .bind(project)
            .bind(&case.child.issuer_id)
            .execute(&mut *db)
            .await
            .unwrap();
    }
    db.commit().await.unwrap();
}

async fn assert_physical_grants(case: &Case, project: &str, workspace: &str) {
    let ids = [MACHINE_ID, &case.root.issuer_id, &case.child.issuer_id];
    let grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_grants g
         LEFT JOIN checklist.session_projects sp ON sp.project_id=g.project_id AND sp.session_id=g.issuer_id
         WHERE g.project_id=$1 AND g.workspace_id=$2 AND g.issuer_id=ANY($3)
           AND g.capabilities='[\"full\"]' AND g.revoked_at IS NULL
           AND (g.issuer_id=$4 OR (sp.workspace_id=g.workspace_id AND sp.status='active'))",
    )
    .bind(project)
    .bind(workspace)
    .bind(&ids[..])
    .bind(MACHINE_ID)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(grants, 3);
}
