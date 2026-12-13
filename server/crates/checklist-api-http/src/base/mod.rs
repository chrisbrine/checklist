pub use checklist_api_base::target;
use serde_json::{Value, json};

mod query_json;
pub use query_json::{QueryJson, QueryReserve};
mod named_query;
pub use named_query::{matches_query_field, named_query};

pub use checklist_api_base::{
    BoundedRawOutput, JsonSyntax, ReserveOutput, explained_receipt_response, limits, mcp, receipt,
    receipt_unavailable_response, unavailable_receipt,
};

pub(crate) fn apply_media_revision(
    headers: &axum::http::HeaderMap,
    args: &mut serde_json::Map<String, Value>,
) -> Result<(), checklist_store_core::Error> {
    use crate::identity::field;
    use checklist_store_core::Error;
    if let Some(tag) = field(headers, "if-match")? {
        let revision = tag
            .strip_prefix('"')
            .and_then(|tag| tag.strip_suffix('"'))
            .and_then(|tag| tag.split_once('-'))
            .filter(|(_, digest)| {
                digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .and_then(|(revision, _)| revision.parse::<i64>().ok())
            .filter(|rev| *rev > 0)
            .ok_or(Error::InvalidInput)?;
        if args.contains_key("if_match")
            || args
                .get("expected_revision")
                .is_some_and(|val| val.as_i64() != Some(revision))
        {
            return Err(Error::InvalidInput);
        }
        args.insert("expected_revision".into(), json!(revision));
        args.insert("if_match".into(), json!(tag));
    } else if args.contains_key("if_match") {
        return Err(Error::InvalidInput);
    }
    Ok(())
}
