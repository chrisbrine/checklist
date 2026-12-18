use super::{Actor, Current, Fault, effective_policy};
use checklist_domain::identity::Digest;
use serde_json::Value;
use sqlx::PgConnection;
use std::sync::OnceLock;

static READ_SQL: &str = include_str!("native_binding.sql");
static LOCKED_SQL: OnceLock<String> = OnceLock::new();

/// The plain read is a static literal; the locked form is expanded once (CL-684).
fn native_binding_sql(lock: bool) -> &'static str {
    if lock {
        LOCKED_SQL.get_or_init(|| format!("{READ_SQL} FOR SHARE OF b,pg_primary"))
    } else {
        READ_SQL
    }
}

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
        let (provider, domain): (String, String) =
            sqlx::query_as(sqlx::AssertSqlSafe(native_binding_sql(lock)))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_native_binding_sql_is_built_once_from_the_read_sql() {
        let locked = native_binding_sql(true);
        assert!(std::ptr::eq(locked, native_binding_sql(true)));
        assert_eq!(locked, format!("{READ_SQL} FOR SHARE OF b,pg_primary"));
        assert!(!locked.contains("{READ_SQL}"));
        assert!(std::ptr::eq(native_binding_sql(false), READ_SQL));
    }
}
