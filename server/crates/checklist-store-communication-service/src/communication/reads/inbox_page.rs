use super::{inbox_cursor::Page, *};
use std::sync::OnceLock;

#[derive(Serialize)]
struct Delivery<'a> {
    #[serde(flatten)]
    fields: Value,
    message: &'a RawValue,
}

const PREFIX: &str = r#"{"deliveries":["#;
const BETWEEN: &str = r#"],"messages":["#;
const COUNTS: &str = r#"],"skipped_malformed":"#;
const RECOVERY: &str = r#","native_recovery":"#;
const CARRY_DEFERRED: &str = r#","carry_pending":true"#;
const MAX_CONTINUATION: &str = concat!(
    r#","next_cursor":""#,
    "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    r#"","has_more":false"#
);
macro_rules! binds { ($q:expr, $($v:expr),+ $(,)?) => { $q$(.bind($v))+ }; }
pub(super) const INBOX_SELECTED_HEAD: &str = "WITH selected AS MATERIALIZED (
    SELECT candidate.* FROM unnest($1::text[]) AS scope(project)
    CROSS JOIN LATERAL (";
pub(super) const INBOX_BASE_TABLES: &str = "FROM checklist.deliveries d
    JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
    LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id";
pub(super) const INBOX_MALFORMED_EXPR: &str =
    "COALESCE(d.details->'canonical_record_invalid'='true'::jsonb,false)
    OR COALESCE(m.details->'canonical_record_invalid'='true'::jsonb,false) AS malformed";
static INBOX_SQL: OnceLock<String> = OnceLock::new();

fn inbox_sql() -> &'static str {
    INBOX_SQL.get_or_init(|| {
        let recipient = INBOX_RECIPIENT.replace("{DIRECT}", "scope.project=ANY($4)");
        let joins = MESSAGE_JOINS.replace("{SUBJECT_JOINS}", SUBJECT_JOINS);
        format!(
            "WITH selected AS MATERIALIZED (
                SELECT scope.ord, candidate.* FROM (
                    SELECT project, ord FROM unnest($1::text[]) WITH ORDINALITY AS u(project, ord)
                    WHERE NOT $11 OR ord >= $12
                ) AS scope CROSS JOIN LATERAL (
                SELECT d.storage_order, d.id, d.project_id, {INBOX_MALFORMED_EXPR},
                    octet_length(m.body)::bigint + COALESCE(octet_length(m.content_source),0) > $9 AS oversized
                {INBOX_BASE_TABLES}
                WHERE d.project_id=scope.project AND d.recipient_session_id=$2 AND d.recipient_generation=$3
                  AND d.storage_order > CASE WHEN $11 AND scope.ord > $12 THEN 0::bigint ELSE $7 END
                  AND d.state IN ('queued','acknowledged','addressed')
                  AND ($10::text IS NULL OR d.recipient_attempt_id=$10) AND ({recipient})
                ORDER BY d.storage_order LIMIT $8
            ) AS candidate ORDER BY CASE WHEN $11 THEN scope.ord ELSE 0 END, candidate.storage_order LIMIT $8 )
            SELECT selected.ord::bigint AS project_ord, selected.storage_order,
                CASE WHEN NOT selected.malformed AND NOT selected.oversized
                     THEN {DELIVERY_FIELDS} || {ACTIVE_DELIVERY_FIELDS} END AS delivery,
                CASE WHEN NOT selected.malformed AND NOT selected.oversized THEN {MESSAGE_FIELDS} || {MESSAGE_SUBJECT} END AS message,
                CASE WHEN NOT selected.malformed AND NOT selected.oversized THEN m.content_source END AS content_source,
                selected.malformed,selected.oversized
             FROM selected JOIN checklist.deliveries d ON d.project_id=selected.project_id AND d.id=selected.id
             JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
             {joins} ORDER BY CASE WHEN $11 THEN selected.ord ELSE 0 END, selected.storage_order"
        )
    })
}

pub(super) struct Inbox {
    budget: InboxBudget,
    deliveries: String,
    messages: String,
    skipped: i64,
    remaining: i64,
    visible: usize,
    recovery: String,
    carry: &'static str,
    continuation: String,
}

pub(super) struct Scope<'a> {
    pub(super) caller: &'a Subject,
    pub(super) projects: &'a [String],
    pub(super) eligible: &'a [String],
    pub(super) designation: Option<(Uuid, i64)>,
}

impl<'a> Scope<'a> {
    pub(super) fn new(
        caller: &'a Subject,
        projects: &'a [String],
        eligible: &'a [String],
        designation: Option<(Uuid, i64)>,
    ) -> Self {
        Self {
            caller,
            projects,
            eligible,
            designation,
        }
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    project_ord: i64,
    storage_order: i64,
    delivery: Option<Value>,
    message: Option<Value>,
    content_source: Option<String>,
    malformed: bool,
    oversized: bool,
}

impl Inbox {
    pub(super) fn new(
        mut budget: InboxBudget,
        native_recovery: Vec<Value>,
        carry_deferred: bool,
    ) -> Result<Self, ReadError> {
        let recovery = serde_json::to_string(&native_recovery).map_err(|_| Error::Conflict)?;
        let carry = if carry_deferred { CARRY_DEFERRED } else { "" };
        for part in [
            PREFIX, BETWEEN, COUNTS, "0", RECOVERY, &recovery, carry, "}",
        ] {
            budget.charge(part)?;
        }
        Ok(Self {
            budget,
            deliveries: String::new(),
            messages: String::new(),
            skipped: 0,
            remaining: MAX_INBOX_ROWS,
            visible: 0,
            recovery,
            carry,
            continuation: String::new(),
        })
    }

    pub(super) async fn scan(
        &mut self,
        db: &mut PgConnection,
        scope: &Scope<'_>,
    ) -> Result<(), ReadError> {
        if scope.projects.is_empty() {
            return Ok(());
        }
        self.count_unassigned(db, scope.projects, scope.eligible)
            .await?;
        let (mut after_ord, mut after) = (1i64, 0i64);
        loop {
            let (rows, full) = self.load(db, scope, (true, after_ord, after), None).await?;
            for row in rows {
                (after_ord, after) = (row.project_ord, row.storage_order);
                self.append(row)?;
            }
            if !full {
                break;
            }
        }
        Ok(())
    }

    pub(super) async fn paginate(
        &mut self,
        db: &mut PgConnection,
        scope: &Scope<'_>,
        mut page: Page<'_>,
    ) -> Result<(), ReadError> {
        // Reserve the maximum encoded cursor and flag before filling either array.
        self.budget.charge(MAX_CONTINUATION)?;
        self.budget.charge("00000")?; // Remaining digits of skipped_malformed.
        if page.after == 0 && page.attempt.is_none() {
            self.count_unassigned(db, scope.projects, scope.eligible)
                .await?;
        }
        let more = self.fill_page(db, scope, &mut page).await?;
        let next = more.then(|| page.next()).transpose()?;
        self.continuation = format!(r#","next_cursor":{},"has_more":{more}"#, json!(next));
        Ok(())
    }

    async fn fill_page(
        &mut self,
        db: &mut PgConnection,
        scope: &Scope<'_>,
        page: &mut Page<'_>,
    ) -> Result<bool, ReadError> {
        loop {
            let (rows, full) = self
                .load(db, scope, (false, 0, page.after), page.attempt)
                .await?;
            for row in rows {
                let order = row.storage_order;
                if !row.malformed && self.visible == page.limit {
                    return Ok(true);
                }
                if let Err(error) = self.append(row) {
                    return match error {
                        ReadError::Rule("RESULT_TOO_LARGE", _) if self.visible > 0 => Ok(true),
                        error => Err(error),
                    };
                }
                page.after = order;
            }
            if !full {
                return Ok(false);
            }
        }
    }

    async fn count_unassigned(
        &mut self,
        db: &mut PgConnection,
        projects: &[String],
        eligible: &[String],
    ) -> Result<(), ReadError> {
        let direct: Vec<_> = projects
            .iter()
            .filter(|p| eligible.contains(p))
            .cloned()
            .collect();
        if direct.is_empty() {
            return Ok(());
        }
        let sql = "SELECT count(*) FROM (SELECT 1 FROM checklist.workflow_records \
                   WHERE project_id::text=ANY($1) AND family='malformed_delivery' LIMIT $2) AS unreadable";
        let malformed: i64 = binds!(sqlx::query_scalar(sql), direct, self.remaining + 1)
            .fetch_one(db)
            .await?;
        self.remaining -= malformed;
        if self.remaining < 0 {
            return Err(inbox_too_large());
        }
        self.skipped += malformed;
        Ok(())
    }

    async fn load(
        &self,
        db: &mut PgConnection,
        scope: &Scope<'_>,
        (by_project, after_ord, after): (bool, i64, i64),
        attempt: Option<&str>,
    ) -> Result<(Vec<Row>, bool), ReadError> {
        let limit = 16i64.min(self.remaining + 1);
        let copies = if self.budget.include_text_copy { 4 } else { 2 };
        let blim = i64::try_from(self.budget.bytes / copies).unwrap_or(i64::MAX);
        let (d0, d1) = scope
            .designation
            .map_or((None, None), |(a, b)| (Some(a), Some(b)));
        let (p, id, g, el) = (
            scope.projects,
            scope.caller.id.as_str(),
            scope.caller.generation,
            scope.eligible,
        );
        let q = binds!(sqlx::query_as::<_, Row>(inbox_sql()), p, id, g, el);
        let q = binds!(
            q, d0, d1, after, limit, blim, attempt, by_project, after_ord
        );
        let rows: Vec<Row> = q.fetch(db).try_collect().await?;
        let full = rows.len() == limit as usize;
        Ok((rows, full))
    }

    fn push_entry(&mut self, msg: &str, deliv: &str) -> Result<(), ReadError> {
        let mut budget = self.budget;
        budget.charge(msg)?;
        budget.charge(deliv)?;
        if self.visible > 0 {
            budget.charge(",,")?;
            self.messages.push(',');
            self.deliveries.push(',');
        }
        (self.budget, self.visible) = (budget, self.visible + 1);
        self.messages.push_str(msg);
        self.deliveries.push_str(deliv);
        Ok(())
    }

    fn append(&mut self, row: Row) -> Result<(), ReadError> {
        self.remaining -= 1;
        if self.remaining < 0 {
            return Err(inbox_too_large());
        }
        if row.malformed {
            self.skipped += 1;
            return Ok(());
        }
        if row.oversized {
            return Err(inbox_too_large());
        }
        let (mut deliv, msg) = (
            row.delivery.ok_or(Error::Conflict)?,
            row.message.ok_or(Error::Conflict)?,
        );
        deliv["subject"] = msg["subject"].clone();
        let msg = raw_message(msg, row.content_source.as_deref())?;
        let raw = Delivery {
            fields: deliv,
            message: &msg,
        };
        let d = serde_json::to_string(&raw).map_err(|_| Error::Conflict)?;
        self.push_entry(msg.get(), &d)
    }

    pub(super) fn finish(mut self) -> Result<Box<RawValue>, ReadError> {
        let skipped = self.skipped.to_string();
        if self.continuation.is_empty() {
            self.budget.charge(&skipped[1..])?;
        }
        let out = format!(
            "{PREFIX}{}{BETWEEN}{}{COUNTS}{skipped}{RECOVERY}{}{}{}}}",
            self.deliveries, self.messages, self.recovery, self.carry, self.continuation
        );
        RawValue::from_string(out).map_err(|_| Error::Conflict.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbox_sql_is_built_once_and_continuation_matches_wire_reservation() {
        let sql = inbox_sql();
        assert!(
            std::ptr::eq(sql, inbox_sql())
                && !sql.contains("{DIRECT}")
                && !sql.contains("{SUBJECT_JOINS}")
        );
        assert_eq!(
            MAX_CONTINUATION,
            format!(r#","next_cursor":"{}","has_more":false"#, "A".repeat(59))
        );
    }
}
