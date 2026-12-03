use super::*;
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
pub(super) struct Inbox {
    budget: InboxBudget,
    deliveries: String,
    messages: String,
    skipped: i64,
    remaining: i64,
    recovery: String,
    query: String,
}
struct Scan<'a> {
    caller: &'a Subject,
    designation: Option<(Uuid, i64)>,
    query: &'a str,
}
impl Inbox {
    pub(super) fn new(
        mut budget: InboxBudget,
        native_recovery: Vec<Value>,
    ) -> Result<Self, ReadError> {
        let recovery = serde_json::to_string(&native_recovery).map_err(|_| Error::Conflict)?;
        for part in [PREFIX, BETWEEN, COUNTS, "0", RECOVERY, &recovery, "}"] {
            budget.charge(part)?;
        }

        let query = format!(
        "SELECT d.storage_order,
            CASE WHEN NOT flags.malformed AND NOT flags.oversized THEN {DELIVERY_FIELDS} || {ACTIVE_DELIVERY_FIELDS} END,
            CASE WHEN NOT flags.malformed AND NOT flags.oversized THEN {MESSAGE_FIELDS} END,
            CASE WHEN NOT flags.malformed AND NOT flags.oversized THEN m.content_source END,
            flags.malformed,flags.oversized
         FROM checklist.deliveries d JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
         {MESSAGE_JOINS}
         CROSS JOIN LATERAL (
            SELECT COALESCE(d.details->'canonical_record_invalid'='true'::jsonb,false)
                    OR COALESCE(m.details->'canonical_record_invalid'='true'::jsonb,false) AS malformed,
                octet_length(m.body)::bigint + COALESCE(octet_length(m.content_source),0) > $9 AS oversized
         ) AS flags
         WHERE d.project_id=$1 AND d.recipient_session_id=$2 AND d.recipient_generation=$3
           AND d.storage_order>$4 AND d.state IN ('queued','acknowledged','addressed') AND NOT COALESCE(t.purged,false)
           AND (($7 AND NOT (d.details ? 'recipient_designation_id'))
                OR d.details->>'recipient_designation_id'=$5::uuid::text)
           AND (NOT(d.details ? 'recipient_grant')
                OR d.details->'recipient_grant'->>'project_grant_generation'= CASE
                    WHEN d.details ? 'recipient_designation_id' THEN $8::bigint::text
                    ELSE (SELECT g.generation::text FROM checklist.project_grants g
                        WHERE g.project_id=$1 AND g.issuer_id=$2 AND g.revoked_at IS NULL)
                END)
           AND (m.conversation_id IS NULL OR EXISTS (
             SELECT 1 FROM checklist.conversation_participants cp WHERE cp.project_id=m.project_id
               AND cp.conversation_id=m.conversation_id AND cp.session_id=$2 AND cp.generation=$3))
         ORDER BY d.storage_order LIMIT $6");
        Ok(Self {
            budget,
            deliveries: String::new(),
            messages: String::new(),
            skipped: 0,
            remaining: MAX_INBOX_ROWS,
            recovery,
            query,
        })
    }
    pub(super) async fn scan(
        &mut self,
        db: &mut PgConnection,
        caller: &Subject,
        projects: Vec<String>,
        eligible_projects: &[String],
        designation: Option<(Uuid, i64)>,
    ) -> Result<(), ReadError> {
        let query = std::mem::take(&mut self.query);
        let scan = Scan {
            caller,
            designation,
            query: &query,
        };
        for project in projects {
            let direct = eligible_projects.contains(&project);
            // Imported unreadable rows with no determinable recipient are count-only.
            let malformed = sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM (SELECT 1 FROM checklist.workflow_records
             WHERE $3 AND project_id=$1 AND family='malformed_delivery' LIMIT $2) AS unreadable",
            )
            .bind(&project)
            .bind(self.remaining + 1)
            .bind(direct)
            .fetch_one(&mut *db)
            .await?;
            self.remaining -= malformed;
            if self.remaining < 0 {
                return Err(inbox_too_large());
            }
            self.skipped += malformed;
            self.scan_project(db, &project, direct, &scan).await?;
        }
        Ok(())
    }
    async fn scan_project(
        &mut self,
        db: &mut PgConnection,
        project: &str,
        direct: bool,
        scan: &Scan<'_>,
    ) -> Result<(), ReadError> {
        let mut after = 0;
        loop {
            let limit = 16i64.min(self.remaining + 1);
            // Both arrays contain the body. MCP encodes the whole reply twice.
            let copies = if self.budget.include_text_copy { 4 } else { 2 };
            let body_limit = i64::try_from(self.budget.bytes / copies).unwrap_or(i64::MAX);
            let mut page = sqlx::query_as::<
                _,
                (
                    i64,
                    Option<Value>,
                    Option<Value>,
                    Option<String>,
                    bool,
                    bool,
                ),
            >(sqlx::AssertSqlSafe(scan.query))
            .bind(project)
            .bind(scan.caller.id.as_str())
            .bind(scan.caller.generation)
            .bind(after)
            .bind(scan.designation.map(|d| d.0))
            .bind(limit)
            .bind(direct)
            .bind(scan.designation.map(|d| d.1))
            .bind(body_limit)
            .fetch(&mut *db);
            let mut rows = 0;
            while let Some((order, delivery, message, content, malformed, oversized)) =
                page.try_next().await?
            {
                after = order;
                rows += 1;
                self.append(delivery, message, content, malformed, oversized)?;
            }
            if rows < limit {
                break;
            }
        }
        Ok(())
    }
    fn append(
        &mut self,
        delivery: Option<Value>,
        message: Option<Value>,
        content: Option<String>,
        malformed: bool,
        oversized: bool,
    ) -> Result<(), ReadError> {
        self.remaining -= 1;
        if self.remaining < 0 {
            return Err(inbox_too_large());
        }
        if malformed {
            self.skipped += 1;
            return Ok(());
        }
        if oversized {
            return Err(inbox_too_large());
        }
        let mut delivery = delivery.ok_or(Error::Conflict)?;
        let message = message.ok_or(Error::Conflict)?;
        delivery["subject"] = message["subject"].clone();
        let message = raw_message(message, content.as_deref())?;
        let delivery = serde_json::to_string(&Delivery {
            fields: delivery,
            message: &message,
        })
        .map_err(|_| Error::Conflict)?;
        self.budget.charge(message.get())?;
        self.budget.charge(&delivery)?;
        if !self.messages.is_empty() {
            self.budget.charge(",,")?;
            self.messages.push(',');
            self.deliveries.push(',');
        }
        self.messages.push_str(message.get());
        self.deliveries.push_str(&delivery);
        Ok(())
    }
    pub(super) fn finish(mut self) -> Result<Box<RawValue>, ReadError> {
        let skipped = self.skipped.to_string();
        self.budget.charge(&skipped[1..])?;
        let deliveries = self.deliveries;
        let messages = self.messages;
        let recovery = self.recovery;
        RawValue::from_string(format!(
            "{PREFIX}{deliveries}{BETWEEN}{messages}{COUNTS}{skipped}{RECOVERY}{recovery}}}"
        ))
        .map_err(|_| Error::Conflict.into())
    }
}
