use super::*;
use checklist_api::base::framing::{ChargedWriter, FrameBudget, PROJECTION_CHUNK_BYTES};
use tokio::sync::OwnedSemaphorePermit;

impl McpService {
    pub(super) async fn raw_read(
        &self,
        ext: &Extensions,
        access: &str,
        method: &str,
        args: &Value,
        inbox_budget: InboxBudget,
    ) -> Result<(String, Option<OwnedSemaphorePermit>), ReadError> {
        let project = args["project_id"].as_str();
        if method == "session_inbox" {
            return self.read_inbox(access, project, args, inbox_budget).await;
        }
        self.read_history(ext, access, project, args).await
    }

    async fn read_inbox(
        &self,
        access: &str,
        project: Option<&str>,
        args: &Value,
        inbox_budget: InboxBudget,
    ) -> Result<(String, Option<OwnedSemaphorePermit>), ReadError> {
        let page = checklist_store_runtime::communication::InboxQuery::from_args(args)?;
        let CommunicationProjection::Raw(payload) = self
            .core
            .config()
            .identity
            .communication_read_bounded(
                access,
                CommunicationRead::Inbox(project),
                Some((inbox_budget, page)),
            )
            .await?
        else {
            return Err(Error::Conflict.into());
        };
        Ok((payload.get().into(), None))
    }

    async fn read_history(
        &self,
        ext: &Extensions,
        access: &str,
        project: Option<&str>,
        args: &Value,
    ) -> Result<(String, Option<OwnedSemaphorePermit>), ReadError> {
        let config = self.core.config();
        let mut fields = args.as_object().cloned().ok_or(Error::InvalidInput)?;
        fields.remove("project_id");
        let input: checklist_api::activity::HistoryInput =
            serde_json::from_value(Value::Object(fields)).map_err(|_| Error::InvalidInput)?;
        let auth = ActivityAuthority::new(config.identity.clone(), access)?;
        let budget = ext.get::<FrameBudget>();
        // MCP includes both the raw value and its escaped compatibility copy.
        let mut output = ChargedWriter::new(budget, BOUNDED_RAW_BYTES / 3, PROJECTION_CHUNK_BYTES)
            .map_err(|_| ReadError::Rule("PROJECTION_BUSY", json!({})))?;
        config
            .store
            .activity_history(
                &auth,
                self.core.cursor(),
                HistoryQuery {
                    project: project.ok_or(Error::InvalidInput)?,
                    subject: input.subject()?,
                    after: input.cursor.as_deref(),
                    limit: input.limit,
                },
                &mut output,
            )
            .await?;
        let (bytes, permit) = output
            .finish(None)
            .map_err(|_| ReadError::Rule("PROJECTION_BUSY", json!({})))?;
        let text = String::from_utf8(bytes).map_err(|_| Error::Conflict)?;
        Ok((text, permit))
    }
}
