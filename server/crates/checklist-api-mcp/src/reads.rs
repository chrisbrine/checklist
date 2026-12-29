use super::*;
use checklist_api::base::framing::{
    ChargedWriter, FrameBudget, FrameError, PROJECTION_CHUNK_BYTES,
};
use tokio::sync::OwnedSemaphorePermit;

fn history_frame_error(error: FrameError) -> ReadError {
    match error {
        FrameError::TooLarge => ReadError::Rule("RESULT_TOO_LARGE", json!({})),
        _ => ReadError::Rule("PROJECTION_BUSY", json!({})),
    }
}

fn finish_history_output(
    result: Result<(), ReadError>,
    output: ChargedWriter<'_>,
) -> Result<(String, Option<OwnedSemaphorePermit>), ReadError> {
    if let Err(err) = result {
        return Err(output.error().map_or(err, history_frame_error));
    }
    let (bytes, permit) = output.finish(None).map_err(history_frame_error)?;
    let text = String::from_utf8(bytes).map_err(|_| Error::Conflict)?;
    Ok((text, permit))
}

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
            .map_err(history_frame_error)?;
        let result = config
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
            .await;
        finish_history_output(result, output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Write};

    fn simulate_store_output_error(err: io::Error) -> ReadError {
        if err.kind() == io::ErrorKind::WouldBlock {
            ReadError::Rule("PROJECTION_BUSY", json!({}))
        } else {
            Error::Conflict.into()
        }
    }

    #[test]
    fn read_history_maps_too_large_and_busy_without_returning_conflict() {
        let budget = FrameBudget::default();

        // Overflowing the max output cap records FrameError::TooLarge and
        // yields io::ErrorKind::Other -> activity_history turns that into
        // Error::Conflict, which finish_history_output must classify as RESULT_TOO_LARGE.
        let mut oversized = ChargedWriter::new(Some(&budget), 64, 32).unwrap();
        let err = oversized
            .write_all(&[b'x'; 128])
            .map_err(simulate_store_output_error);
        assert!(matches!(
            finish_history_output(err, oversized),
            Err(ReadError::Rule("RESULT_TOO_LARGE", _))
        ));

        // Exhausting the shared FrameBudget records FrameError::Busy -> PROJECTION_BUSY.
        let tight = FrameBudget::default();
        let mut writer = ChargedWriter::new(Some(&tight), 64 * 1024, 16 * 1024).unwrap();
        let held = tight
            .reserve(checklist_api::base::limits::TRANSIENT_BYTES - 16 * 1024)
            .unwrap();
        let busy_err = writer
            .write_all(&[b'y'; 32 * 1024])
            .map_err(simulate_store_output_error);
        assert!(matches!(
            finish_history_output(busy_err, writer),
            Err(ReadError::Rule("PROJECTION_BUSY", _))
        ));
        drop(held);

        // Domain errors unrelated to ChargedWriter propagate unchanged.
        let untouched = ChargedWriter::new(Some(&budget), 1024, 256).unwrap();
        assert!(matches!(
            finish_history_output(Err(Error::NotFound.into()), untouched),
            Err(ReadError::Auth(AuthError::Store(Error::NotFound)))
        ));

        // Normal writes return UTF-8 JSON and hold a charged permit until dropped.
        let mut ok_writer = ChargedWriter::new(Some(&budget), 1024, 256).unwrap();
        ok_writer.write_all(br#"{"items":[]}"#).unwrap();
        let (text, permit) = finish_history_output(Ok(()), ok_writer).unwrap();
        assert_eq!(text, r#"{"items":[]}"#);
        assert!(permit.is_some());
    }
}
