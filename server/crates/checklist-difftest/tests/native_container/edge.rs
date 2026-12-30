use super::*;
use sqlx::PgConnection;

#[checklist_test_pg::pg_test]
async fn documented_edge_role_admits_primary_sibling_and_wildcard_objects() {
    let case = Case::new("codex", true, true).await;
    let wildcard = case.http.create_project(&case.fixture).await;
    let mut db = case.fixture.pool.begin().await.unwrap();
    adopt_edge_role(&mut db).await;
    let can_read_projects: bool = sqlx::query_scalar(
        "SELECT has_table_privilege(current_user,'checklist.projects','SELECT')",
    )
    .fetch_one(&mut *db)
    .await
    .unwrap();
    assert!(!can_read_projects);
    for project in [PROJECT, OTHER_PROJECT, wildcard.as_str()] {
        assert_authority(
            &mut db,
            &case.root.issuer_id,
            project,
            "worker",
            "attachment_add",
        )
        .await;
        assert_authority(
            &mut db,
            &case.root.issuer_id,
            project,
            "reviewer",
            "review_evidence_add",
        )
        .await;
    }
    db.rollback().await.unwrap();
}

async fn assert_authority(
    db: &mut PgConnection,
    issuer: &str,
    project: &str,
    role: &str,
    action: &str,
) {
    let permitted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.object_authority($1,$2,false,$3,$4,true))",
    )
    .bind(issuer)
    .bind(project)
    .bind(role)
    .bind(action)
    .fetch_one(db)
    .await
    .unwrap();
    assert!(permitted, "{project}/{role}/{action}");
}

async fn adopt_edge_role(db: &mut PgConnection) {
    let deployment = include_str!("../../../../../deploy/nalgrove/README.md");
    let (grants, _) = deployment
        .split_once("\\if :{?edge}\n")
        .unwrap()
        .1
        .split_once("\\endif")
        .unwrap();
    let database: String = sqlx::query_scalar("SELECT quote_ident(current_database())")
        .fetch_one(&mut *db)
        .await
        .unwrap();
    let grants = grants
        .replace(":\"edge\"", "fixture_transfer_edge")
        .replace(":\"target_db\"", &database);
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE ROLE fixture_transfer_edge NOLOGIN NOINHERIT;
         {grants}
         SET LOCAL ROLE fixture_transfer_edge;"
    )))
    .execute(db)
    .await
    .unwrap();
}
