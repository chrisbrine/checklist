use super::*;

#[derive(Clone, Copy)]
pub struct InboxQuery<'a> {
    pub attempt: Option<&'a str>,
    pub cursor: Option<&'a str>,
    pub limit: Option<u64>,
}

impl<'a> InboxQuery<'a> {
    /// Any page selector, including a `limit` alone, selects a paged read.
    pub fn from_args(args: &'a Value) -> Result<Option<Self>, ReadError> {
        let attempt = args["attempt_id"].as_str();
        let cursor = args["cursor"].as_str();
        let limit = page_limit(&args["limit"])?;
        Ok(
            (attempt.is_some() || cursor.is_some() || limit.is_some()).then_some(Self {
                attempt,
                cursor,
                limit,
            }),
        )
    }
}

/// The schema declares `limit` a JSON integer of at least 0, which admits
/// integer-valued numbers such as `1.0` and `-0`. Those page like the
/// equivalent integer; any other value is refused with its field.
fn page_limit(value: &Value) -> Result<Option<u64>, ReadError> {
    if value.is_null() {
        return Ok(None);
    }
    if let Some(limit) = value.as_u64() {
        return Ok(Some(limit));
    }
    match value.as_f64() {
        // A float cast saturates, and the page size is capped later.
        Some(limit) if limit.fract() == 0.0 && limit >= 0.0 => Ok(Some(limit as u64)),
        _ => Err(ReadError::Rule(
            "INVALID_INPUT",
            json!({"field":"limit","expected":"integer of at least 0"}),
        )),
    }
}

pub struct InboxPageInput<'a> {
    pub query: InboxQuery<'a>,
    pub project: Option<&'a str>,
    pub key: &'a [u8],
}

pub(super) struct Page<'a> {
    pub(super) after: i64,
    pub(super) attempt: Option<&'a str>,
    pub(super) limit: usize,
    binding: String,
    now: i64,
    key: &'a [u8],
}

impl<'a> Page<'a> {
    pub(super) async fn open(
        db: &mut PgConnection,
        caller: &Subject,
        projects: &[String],
        designation: Option<(Uuid, i64)>,
        input: InboxPageInput<'a>,
    ) -> Result<Self, ReadError> {
        let InboxPageInput {
            query,
            key,
            project,
        } = input;
        let limit = match query.limit {
            None | Some(0) => 50,
            Some(limit) => limit.min(200) as usize,
        };
        let (incarnation, now): (Uuid, i64) = sqlx::query_as(
            "SELECT incarnation,EXTRACT(EPOCH FROM statement_timestamp())::bigint
               FROM checklist.installation",
        )
        .fetch_one(&mut *db)
        .await?;
        let grants: Vec<(String, i64)> = sqlx::query_as(
            "SELECT project_id::text,generation::bigint FROM checklist.project_grants
               WHERE issuer_id=$1 AND revoked_at IS NULL AND project_id::text=ANY($2)
               ORDER BY project_id",
        )
        .bind(caller.id.as_str())
        .bind(projects)
        .fetch_all(db)
        .await?;
        let binding = Digest::canonical(&(
            "session_inbox",
            incarnation,
            &caller.id,
            caller.epoch,
            caller.generation,
            project,
            query.attempt,
            projects,
            grants,
            designation,
        ))
        .map_err(Error::from)?
        .to_string();
        let after = query
            .cursor
            .map(|cursor| checklist_store_cursors::open_page(cursor, &binding, now, key))
            .transpose()?
            .unwrap_or(0);
        Ok(Self {
            after,
            attempt: query.attempt,
            limit,
            binding,
            now,
            key,
        })
    }

    pub(super) fn next(&self) -> Result<String, Error> {
        checklist_store_cursors::seal_page(self.after, &self.binding, self.now, self.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limit(value: Value) -> Result<Option<u64>, ReadError> {
        InboxQuery::from_args(&json!({"limit":value})).map(|query| query.and_then(|q| q.limit))
    }

    #[test]
    fn every_schema_valid_limit_selects_a_page() {
        assert_eq!(limit(json!(1)).unwrap(), Some(1));
        assert_eq!(limit(json!(1.0)).unwrap(), Some(1));
        assert_eq!(limit(serde_json::from_str("-0").unwrap()).unwrap(), Some(0));
        assert_eq!(limit(json!(-0.0)).unwrap(), Some(0));
        assert_eq!(limit(json!(1e30)).unwrap(), Some(u64::MAX));
        assert!(InboxQuery::from_args(&json!({})).unwrap().is_none());
        for refused in [json!(1.5), json!(-1), json!("1"), json!(true)] {
            assert!(matches!(
                limit(refused),
                Err(ReadError::Rule("INVALID_INPUT", details)) if details["field"] == "limit"
            ));
        }
    }
}
