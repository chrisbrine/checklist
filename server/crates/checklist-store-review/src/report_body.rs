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
mod tests {
    use super::*;

    #[test]
    fn report_digest_covers_the_serialized_measures() {
        let body = "Reviewer observation";
        let mut args = json!({"title":"Report","body":body});
        let plain = parse_report(&args).unwrap();
        assert_eq!(plain.bytes.as_ref(), body.as_bytes());
        assert_eq!(plain.digest, Digest::hash(body.as_bytes()));
        args["measures"] =
            json!([{"name":"latency","unit":"ms","limit":12,"before":10,"after":13}]);
        let measured = parse_report(&args).unwrap();
        let bytes = std::str::from_utf8(&measured.bytes).unwrap();
        let (_, json) = bytes.rsplit_once(":\n").unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(json).unwrap(),
            args["measures"]
        );
        assert_eq!(measured.digest, Digest::hash(bytes.as_bytes()));
    }

    #[test]
    fn body_limit_is_64000_bytes_with_a_named_refusal() {
        let measures = json!([{"name":"latency","unit":"ms","limit":12,"before":10,"after":11}]);
        let mut args = json!({"title":"Report","body":"a".repeat(BODY_LIMIT),"measures":measures});
        assert!(parse_report(&args).is_ok());
        args["body"] = json!("a".repeat(BODY_LIMIT + 1));
        let Err(Fault::Rule("INVALID_INPUT", details)) = parse_report(&args) else {
            panic!("a body above the limit must name its field");
        };
        assert_eq!(details["field"], "body");
        args["body"] = json!("é".repeat(BODY_LIMIT / 2 + 1));
        assert!(parse_report(&args).is_err());
    }

    #[test]
    fn invalid_report_measure_names_its_field() {
        let args = json!({"title":"Report","body":"Observation","measures":[
            {"name":"latency","unit":"ms","limit":12,"before":10,"after":false}
        ]});
        let Err(Fault::Rule("INVALID_INPUT", details)) = parse_report(&args) else {
            panic!("expected a structured measure refusal");
        };
        assert_eq!(details["field"], "measures[0].after");
    }
}
