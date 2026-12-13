use super::*;

impl Registry {
    pub(super) async fn raw_read(
        &self,
        access: &str,
        method: &str,
        args: &Value,
        inbox_budget: InboxBudget,
    ) -> Result<String, ReadError> {
        let config = &self.0.config;
        let project = args["project_id"].as_str();
        if method == "session_inbox" {
            let page = checklist_store_runtime::communication::InboxQuery::from_args(args)?;
            let CommunicationProjection::Raw(payload) = config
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
            return Ok(payload.get().into());
        }
        let mut fields = args.as_object().cloned().ok_or(Error::InvalidInput)?;
        fields.remove("project_id");
        let input: checklist_api::activity::HistoryInput =
            serde_json::from_value(Value::Object(fields)).map_err(|_| Error::InvalidInput)?;
        let auth = ActivityAuthority::new(config.identity.clone(), access)?;
        let mut output = HistoryFrame(Vec::new());
        config
            .store
            .activity_history(
                &auth,
                &self.0.cursor,
                HistoryQuery {
                    project: project.ok_or(Error::InvalidInput)?,
                    subject: input.subject()?,
                    after: input.cursor.as_deref(),
                    limit: input.limit,
                },
                &mut output,
            )
            .await?;
        String::from_utf8(output.0).map_err(|_| Error::Conflict.into())
    }
}

struct HistoryFrame(Vec<u8>);

impl std::io::Write for HistoryFrame {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        // MCP includes both the raw value and its escaped compatibility copy.
        if self.0.len().saturating_add(bytes.len()) > super::super::BOUNDED_RAW_BYTES / 3 {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
