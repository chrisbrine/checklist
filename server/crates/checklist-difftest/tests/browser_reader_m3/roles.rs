use super::Fixture;
use serde_json::Value;
use sqlx::ConnectOptions;
use uuid::Uuid;

const DOCS: &str = include_str!("../../../../../deploy/nalgrove/README.md");

pub(super) struct Profile {
    edge: String,
}

impl Profile {
    pub(super) async fn create(f: &Fixture) -> Self {
        let tag = Uuid::new_v4().simple().to_string();
        let role = |name| format!("m3_{name}_{tag}");
        let (api, recovery, dump, edge, api_login) = (
            role("api"),
            role("rec"),
            role("dump"),
            role("edge"),
            role("login"),
        );
        let mut tx = f.pool.begin().await.unwrap();
        for role in [&api, &recovery, &dump, &edge, &api_login] {
            run(&mut tx, format!("CREATE ROLE {role} LOGIN")).await;
        }
        grant_base(&mut tx, &edge).await;
        for (role, access) in [
            (&api, "SELECT,INSERT,UPDATE,DELETE"),
            (&recovery, "SELECT"),
            (&dump, "SELECT"),
        ] {
            run(
                &mut tx,
                format!("GRANT {access} ON checklist.identity_browser_read_holds TO {role}"),
            )
            .await;
        }
        let delta = DOCS
            .split_once("**070215 grant delta** (objects profile)\n\n```sql\n")
            .unwrap()
            .1
            .split_once("```")
            .unwrap()
            .0;
        let sql = [
            ("api", &api),
            ("recovery", &recovery),
            ("dump", &dump),
            ("edge", &edge),
            ("api_login", &api_login),
        ]
        .into_iter()
        .fold(delta.to_owned(), |sql, (key, value)| {
            sql.replace(&format!(":\"{key}\""), value)
        });
        run(&mut tx, sql).await;
        tx.commit().await.unwrap();
        profile_acl(f, [&api, &recovery, &dump, &edge, &api_login]).await;
        Self { edge }
    }

    pub(super) fn dsn(&self, f: &Fixture) -> String {
        let mut uri = f.pool.connect_options().to_url_lossy();
        uri.set_username(&self.edge).unwrap();
        uri.to_string()
    }
}

async fn grant_base(db: &mut sqlx::PgConnection, edge: &str) {
    const END: &str = "checklist.lock_portable_transfer(uuid, uuid, text, bigint) TO :\"edge\";";
    let (body, _) = DOCS
        .split_once("-- Admission, authority checks and retained object lookups.")
        .unwrap()
        .1
        .split_once(END)
        .unwrap();
    let grants = format!("GRANT USAGE ON SCHEMA checklist TO {edge}; {body}{END}");
    run(db, grants.replace(":\"edge\"", edge)).await;
}

async fn run(db: &mut sqlx::PgConnection, statement: String) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
        .execute(db)
        .await
        .unwrap();
}

async fn profile_acl(f: &Fixture, roles: [&str; 5]) {
    for (idx, role) in roles.into_iter().enumerate() {
        let grants: (bool, bool, bool, bool) = sqlx::query_as(
            "SELECT has_function_privilege($1,'checklist.object_authority(text,text,boolean,text,text,boolean,uuid)','EXECUTE'),
                 has_function_privilege($1,'checklist.object_authority(text,text,boolean,text,text,boolean)','EXECUTE'),
                 has_column_privilege($1,'checklist.identity_browser_read_holds','release_verifier','SELECT'),
                 has_column_privilege($1,'checklist.identity_browser_read_holds','hold_id','UPDATE')",
        ).bind(role).fetch_one(&f.pool).await.unwrap();
        assert_eq!(
            grants,
            (
                matches!(idx, 0 | 3),
                matches!(idx, 0 | 1 | 3),
                idx < 3,
                matches!(idx, 0 | 3)
            )
        );
    }
}

pub(super) async fn assert_authority(
    f: &Fixture,
    profile: &Profile,
    lease: &Value,
    expected: bool,
) {
    let id = Uuid::parse_str(
        lease["transfer"]["headers"]["x-checklist-grant"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let (issuer, project): (String, String) = sqlx::query_as(
        "SELECT b.issuer_id::text,b.project_id::text FROM checklist.identity_browser_read_holds b
         JOIN checklist.transfer_grants g ON g.hold_id=b.hold_id WHERE g.id=$1",
    )
    .bind(id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    run(&mut tx, format!("SET LOCAL ROLE {}", profile.edge)).await;
    let yes: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.object_authority($1,$2,false,'browser_reader','media_read',false,$3))",
    ).bind(issuer).bind(project).bind(id).fetch_one(&mut *tx).await.unwrap();
    assert_eq!(yes, expected);
    let error = sqlx::query("SELECT release_verifier FROM checklist.identity_browser_read_holds")
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(
        error
            .as_database_error()
            .and_then(|db| db.code())
            .as_deref(),
        Some("42501")
    );
}

pub(super) async fn tamper_grant(f: &Fixture, edge: &super::objects::EdgeFixture, lease: &Value) {
    let id = Uuid::parse_str(
        lease["transfer"]["headers"]["x-checklist-grant"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let original: Value =
        sqlx::query_scalar("SELECT locator::jsonb FROM checklist.transfer_grants WHERE id=$1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let mut changed = original.clone();
    changed["browser_scope"]["object_version"] = serde_json::json!(2);
    replace_binding(f, id, changed).await;
    binding_refused(edge, lease).await;
    let mut mixed = original.clone();
    mixed["agent_scope"] = serde_json::json!({"role":"worker","capability":"attachment_read"});
    replace_binding(f, id, mixed).await;
    binding_refused(edge, lease).await;
    replace_binding(f, id, original).await;
}

pub(super) async fn binding_refused(edge: &super::objects::EdgeFixture, lease: &Value) {
    let status = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        retry_binding(edge, lease),
    )
    .await
    .expect("edge admission lane is available");
    assert_eq!(status, super::StatusCode::FORBIDDEN);
}

async fn retry_binding(edge: &super::objects::EdgeFixture, lease: &Value) -> super::StatusCode {
    loop {
        let reply = edge.read(lease).send().await.unwrap();
        if reply.status() != super::StatusCode::TOO_MANY_REQUESTS {
            return reply.status();
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

async fn replace_binding(f: &Fixture, id: Uuid, binding: Value) {
    sqlx::query("UPDATE checklist.transfer_grants SET locator=$2 WHERE id=$1")
        .bind(id)
        .bind(binding)
        .execute(&f.pool)
        .await
        .unwrap();
}
