use super::{CommandId, Error, OperationRun, ReadError, Receipt, ReceiptBody, Uuid, Value, review};

pub(super) struct ReportIntent<'a> {
    pub(super) report: review::Report<'a>,
    pub(super) target: &'a str,
    pub(super) command: Uuid,
    pub(super) binding: String,
}

// Pre-upgrade intents committed only the original body.
pub(super) fn report_args<'a>(run: &OperationRun, args: &'a Value) -> std::borrow::Cow<'a, Value> {
    if let ReceiptBody::Inline(intent) = &run.intent
        && intent.get("measure_format").is_none()
        && args.get("measures").is_some()
    {
        let mut legacy = args.clone();
        if let Some(fields) = legacy.as_object_mut() {
            fields.remove("measures");
        }
        return std::borrow::Cow::Owned(legacy);
    }
    std::borrow::Cow::Borrowed(args)
}

pub(super) fn report_intent<'a>(
    run: &'a OperationRun,
    receipt: &Receipt,
    operation: Uuid,
    args: &'a Value,
) -> Result<ReportIntent<'a>, ReadError> {
    let ReceiptBody::Inline(intent) = &run.intent else {
        return Err(Error::Conflict.into());
    };
    let report = review::report_input(args)?;
    let target = intent["task_id"].as_str().ok_or(Error::Conflict)?;
    if intent["size"].as_u64() != Some(report.bytes.len() as u64)
        || intent["sha256"].as_str() != Some(&report.digest.to_string())
    {
        return Err(Error::Conflict.into());
    }
    let command = receipt.command_id.parse::<CommandId>()?.as_uuid();
    let binding = format!("review-report:{}", operation);
    Ok(ReportIntent {
        report,
        target,
        command,
        binding,
    })
}
