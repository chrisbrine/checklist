use super::{Admission, Fault, Method, Record, rule};
use checklist_store_core::media_round_refusal;

/// Refuse a round that does not take files or a publication. Only the owner may add files to an
/// Open round.
pub(super) fn accept(round: &Record, method: Method, auth: &Admission) -> Result<(), Fault> {
    let allowed: &[&str] = if auth.owner || method == Method::Publish {
        &["draft", "open"]
    } else {
        &["draft"]
    };
    let state = &round.body["state"];
    if allowed.iter().any(|name| state == name) {
        return Ok(());
    }
    if state == "open" {
        return Err(rule("MEDIA_ROUND_NOT_DRAFT"));
    }
    let details = media_round_refusal::details(method.name(), &round.body, allowed);
    Err(Fault::Rule("MEDIA_ROUND_CLOSED", details))
}
