use super::{Actor, Current, Fault, effective_policy};
use checklist_domain::identity::Digest;
use serde_json::Value;
use sqlx::PgConnection;

pub(super) struct NativeBinding {
    pub(super) provider: String,
    pub(super) domain_digest: String,
}

impl NativeBinding {
    pub(super) async fn read(
        db: &mut PgConnection,
        project_id: &str,
        actor: &Actor,
        project: &Value,
        lock: bool,
    ) -> Result<Self, Fault> {
        let sql = include_str!("native_binding.sql");
        let sql = if lock {
            format!("{sql} FOR SHARE OF b,pg_primary")
        } else {
            sql.to_owned()
        };
        let (provider, domain): (String, String) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(&actor.issuer)
            .bind(project_id)
            .bind(actor.generation)
            .bind(&actor.principal)
            .fetch_optional(db)
            .await?
            .ok_or_else(|| Fault::code("ACTUAL_SESSION_REQUIRED"))?;
        let policy = effective_policy(&project["policy"], "");
        let permitted = [
            &policy["allowed_providers"],
            &policy["roles"]["coordinator"]["providers"],
        ]
        .into_iter()
        .all(|rule| {
            rule.as_array()
                .is_some_and(|rows| rows.iter().any(|row| row == &provider))
        });
        if !matches!(provider.as_str(), "codex" | "claude" | "gemini") || !permitted {
            return Err(Fault::code("POLICY_DENIED"));
        }
        Ok(Self {
            provider,
            domain_digest: Digest::hash(domain.as_bytes()).to_string(),
        })
    }

    pub(super) fn matches(&self, previous: &Current) -> bool {
        previous
            .details
            .get("provider")
            .is_none_or(|value| value == &self.provider)
            && previous
                .details
                .get("execution_domain_digest")
                .is_none_or(|value| value == &self.domain_digest)
    }
}
