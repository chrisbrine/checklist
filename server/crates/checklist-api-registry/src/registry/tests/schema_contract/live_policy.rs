//! A policy proposal for the calls that apply one. `proposal_id` and its
//! `digest` must name a proposal that `policy_propose` saved at the current
//! project revision, so the probe saves a new one before each such call.

use super::samples::LIVE_PROPOSAL;
use super::*;

const PAIRS: &[(&str, &str)] = &[
    ("proposal_id", "digest"),
    ("policy_proposal_id", "policy_digest"),
];

pub(super) async fn refresh(mcp: &Mcp<'_>, args: &mut Value) {
    for &(id, digest) in PAIRS {
        if args.get(id) == Some(&json!(LIVE_PROPOSAL)) {
            let proposal = propose(mcp).await;
            args[id] = proposal["id"].clone();
            args[digest] = proposal["digest"].clone();
        }
    }
}

async fn propose(mcp: &Mcp<'_>) -> Value {
    let args = json!({"policy":{"required_gates":["review"]},"mode":"future_attempts"});
    let reply = mcp.write("policy_propose", args).await;
    assert_eq!(reply["command_outcome"], "succeeded", "{reply}");
    let proposal = &reply["data"];
    assert!(proposal["id"].is_string() && proposal["digest"].is_string(), "{reply}");
    proposal.clone()
}
