use checklist_store_core::Error;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub struct PrivateBinding {
    pub project: Option<String>,
    pub grant: Option<i64>,
    pub method: String,
    pub principal: String,
    pub issuer: String,
    pub kind: String,
    pub generation: i64,
    pub epoch: i64,
}

pub async fn private_binding(db: &mut PgConnection, id: Uuid) -> Result<PrivateBinding, Error> {
    sqlx::query_as(
            "SELECT o.project_id::text AS project,o.grant_generation::bigint AS grant,o.method,o.principal::text,
                 coalesce(r.details#>>'{identity,issuer}','') AS issuer,r.details#>>'{identity,kind}' AS kind,
                 coalesce((r.details#>>'{identity,generation}')::bigint,0) AS generation,
                 (r.details#>>'{identity,authority_epoch}')::bigint AS epoch
             FROM checklist.operations o JOIN checklist.internal_receipts r
               ON r.id='operation-authority:'||o.id::text AND r.family='operation_authority'
               AND r.project_id IS NOT DISTINCT FROM o.project_id
             WHERE o.id=$1",
        ).bind(id).fetch_optional(db).await?.ok_or(Error::NotFound)
}
