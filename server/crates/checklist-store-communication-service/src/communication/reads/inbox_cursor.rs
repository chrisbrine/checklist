use super::*;
pub(super) use checklist_domain::communication::inbox_projection::InboxView;
use checklist_domain::communication::inbox_projection::{parse_action_types, parse_opt_str};

#[derive(Clone, Debug)]
pub struct InboxQuery<'a> {
    pub attempt: Option<&'a str>,
    pub cursor: Option<&'a str>,
    pub limit: Option<u64>,
    pub(super) view: Option<InboxView>,
    pub(super) task_id: Option<&'a str>,
    pub(super) triage_id: Option<&'a str>,
    pub(super) action_types: Option<Vec<String>>,
    pub(super) since_cursor: Option<&'a str>,
    pub(super) delivery_id: Option<&'a str>,
    pub(super) message_id: Option<&'a str>,
    pub(super) notification_ref: Option<&'a str>,
}

impl<'a> InboxQuery<'a> {
    /// Any page, filter, view, or exact-pointer selector enables a scoped inbox read.
    pub fn from_args(args: &'a Value) -> Result<Option<Self>, ReadError> {
        let (attempt, cursor, limit) = (opt_arg(args, "attempt_id")?, opt_arg(args, "cursor")?, page_limit(&args["limit"])?);
        let (view, task_id, triage_id, since_cursor, action_types) = parse_action_filters(args)?;
        let (delivery_id, message_id, notification_ref) = parse_pointer_filters(args)?;
        let query = Self {
            attempt, cursor, limit, view, task_id, triage_id, action_types,
            since_cursor, delivery_id, message_id, notification_ref,
        };
        Ok(query.has_selector().then_some(query))
    }

    fn has_selector(&self) -> bool {
        self.attempt.is_some() || self.cursor.is_some() || self.limit.is_some()
            || self.uses_actionable_view() || self.is_exact_pointer()
    }

    pub(super) fn is_exact_pointer(&self) -> bool {
        self.delivery_id.is_some() || self.message_id.is_some() || self.notification_ref.is_some()
    }

    pub(super) fn uses_actionable_view(&self) -> bool {
        self.view.is_some() || self.task_id.is_some() || self.triage_id.is_some()
            || self.action_types.is_some() || self.since_cursor.is_some()
    }
}

type ActionFilters<'a> = (Option<InboxView>, Option<&'a str>, Option<&'a str>, Option<&'a str>, Option<Vec<String>>);

fn parse_action_filters(args: &Value) -> Result<ActionFilters<'_>, ReadError> {
    let view = parse_view_opt(opt_arg(args, "view")?)?;
    let (task_id, triage_id, since_cursor) = (opt_arg(args, "task_id")?, opt_arg(args, "triage_id")?, opt_arg(args, "since_cursor")?);
    let action_types = parse_action_types(&args["action_types"])
        .map_err(|(f, e)| ReadError::Rule("INVALID_INPUT", json!({"field": f, "expected": e})))?;
    Ok((view, task_id, triage_id, since_cursor, action_types))
}

type PointerFilters<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>);

fn parse_pointer_filters(args: &Value) -> Result<PointerFilters<'_>, ReadError> {
    Ok((opt_arg(args, "delivery_id")?, opt_arg(args, "message_id")?, opt_arg(args, "notification_ref")?))
}

fn opt_arg<'a>(args: &'a Value, field: &'static str) -> Result<Option<&'a str>, ReadError> {
    parse_opt_str(args, field).map_err(|f| ReadError::Rule("INVALID_INPUT", json!({"field": f})))
}

fn parse_view_opt(raw: Option<&str>) -> Result<Option<InboxView>, ReadError> {
    raw.map(|v| {
        InboxView::parse(v)
            .map_err(|(f, e)| ReadError::Rule("INVALID_INPUT", json!({"field": f, "expected": e})))
    })
    .transpose()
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

    #[test]
    fn parses_actionable_filters_and_exact_pointer_selectors() {
        let actionable_args = json!({
            "view": "actionable",
            "task_id": "CL-646",
            "action_types": ["unread", "expects_reply", "blocker"],
            "since_cursor": "cursor-token"
        });
        let query = InboxQuery::from_args(&actionable_args).unwrap().unwrap();
        assert_eq!(query.view, Some(InboxView::Actionable));
        assert_eq!(query.task_id, Some("CL-646"));
        assert_eq!(
            query.action_types.as_deref(),
            Some(&["unread".into(), "expects_reply".into(), "blocker".into()][..])
        );
        assert!(query.uses_actionable_view());
        assert!(!query.is_exact_pointer());

        let exact_args = json!({"notification_ref": "opaque-ref"});
        let exact = InboxQuery::from_args(&exact_args).unwrap().unwrap();
        assert!(exact.is_exact_pointer());

        assert!(matches!(
            InboxQuery::from_args(&json!({"view": "bogus"})),
            Err(ReadError::Rule("INVALID_INPUT", details)) if details["field"] == "view"
        ));
        assert!(matches!(
            InboxQuery::from_args(&json!({"action_types": ["not_real"]})),
            Err(ReadError::Rule("INVALID_INPUT", details)) if details["field"] == "action_types"
        ));
    }
}
