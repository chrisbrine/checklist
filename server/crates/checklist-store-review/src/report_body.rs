use crate::{helpers::text_field as text, manifest};
use checklist_domain::identity::Digest;
use checklist_store_projects::{Fault, ReadError};
use serde_json::{Value, json};
use std::borrow::Cow;

/// The published `review_evidence_add.body` limit, in UTF-8 bytes.
const BODY_LIMIT: usize = 64_000;

/// Validated report bytes for preparation and exact managed publication.
pub struct Report<'a> {
    pub title: &'a str,
    pub bytes: Cow<'a, [u8]>,
    pub digest: Digest,
    pub measures: Option<&'a Value>,
}

pub fn report_input(args: &Value) -> std::result::Result<Report<'_>, ReadError> {
    Ok(parse_report(args)?)
}

pub fn parse_report(args: &Value) -> Result<Report<'_>, Fault> {
    let title = text(args, "title", 4_000)?;
    let body = args["body"]
        .as_str()
        .filter(|body| body.len() <= BODY_LIMIT && !body.trim().is_empty())
        .ok_or_else(|| {
            Fault::Rule(
                "INVALID_INPUT",
                json!({"field":"body","expected":"nonblank text, at most 64000 UTF-8 bytes"}),
            )
        })?;
    let rows = manifest::measures(args, "measures")
        .map_err(|error| Fault::Rule("INVALID_INPUT", error.details()))?;
    let bytes = if rows.is_empty() {
        Cow::Borrowed(body.as_bytes())
    } else {
        Cow::Owned(
            format!(
                "{body}\n\nRecorded measures (upper limits; advisory):\n{}\n",
                args["measures"]
            )
            .into_bytes(),
        )
    };
    let digest = Digest::hash(&bytes);
    Ok(Report {
        title,
        bytes,
        digest,
        measures: args.get("measures"),
    })
}

#[cfg(test)]
#[path = "report_body_tests.rs"]
mod tests;
