use super::{Error, ReadError, Receipt, ReportService};
use checklist_store_core::AuthError;

impl ReportService<'_> {
    pub(super) async fn report_outcome(
        &self,
        access: &str,
        project: &str,
        command_id: &str,
        result: Result<Receipt, ReadError>,
    ) -> Result<Receipt, ReadError> {
        if matches!(
            &result,
            Err(ReadError::Auth(AuthError::Store(error @ Error::Database(_))))
                if transaction_retryable(error.sqlstate())
        ) {
            // Admission already committed. A worker or a final receipt read can fail
            // on either side of publication. Reauthorize and read the durable outcome.
            return self.known_report_receipt(access, project, command_id).await;
        }
        result
    }

    pub(super) async fn known_report_receipt(
        &self,
        access: &str,
        project: &str,
        command_id: &str,
    ) -> Result<Receipt, ReadError> {
        self.fresh_receipt(access, project, command_id)
            .await
            .map_err(|error| projection_error(command_id, error).into())
    }
}

fn projection_error(command_id: &str, error: Error) -> Error {
    match error {
        Error::Database(_) => Error::receipt_unavailable(command_id, error),
        other => other,
    }
}

fn transaction_retryable(sqlstate: Option<&str>) -> bool {
    checklist_store_core::is_lock_contention_sqlstate(sqlstate)
}

#[cfg(test)]
mod tests {
    use super::{Error, projection_error, transaction_retryable};

    #[test]
    fn unreadable_committed_receipt_keeps_its_id_and_authority_errors() {
        let error = projection_error("original", Error::Database(None));
        assert!(
            matches!(error, Error::ReceiptUnavailable { command_id, .. } if command_id == "original")
        );
        assert!(matches!(
            projection_error("original", Error::Unauthorized),
            Error::Unauthorized
        ));
        assert!(matches!(
            projection_error("original", Error::ResultExpired),
            Error::ResultExpired
        ));
    }

    #[test]
    fn only_rolled_back_contention_uses_the_receipt_fallback() {
        for state in ["55P03", "40P01", "40001"] {
            assert!(transaction_retryable(Some(state)));
        }
        for state in [None, Some("23514"), Some("42501")] {
            assert!(!transaction_retryable(state));
        }
    }
}
