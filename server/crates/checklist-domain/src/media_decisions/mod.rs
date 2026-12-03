//! Input rules shared by the media decision and follow-up paths.

use serde_json::Value;
use std::collections::BTreeSet;

pub type Rule = &'static str;
const INVALID: Rule = "INVALID_INPUT";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Method {
    Decide,
    BulkPrepare,
    BulkApply,
    BulkGet,
    Withdraw,
    Suggest,
    AdoptSuggestion,
    DismissSuggestion,
    DecisionList,
    FollowUp,
    ReworkPreview,
    ReworkCreate,
    ContextApprove,
    ContextReconcile,
    RoundFinish,
    RoundSendResult,
    RoundSuccessor,
    RoundDelete,
    DeletionGet,
    ApprovedExamples,
}

use Method::*;

pub const METHODS: &[Method] = &[
    Decide,
    BulkPrepare,
    BulkApply,
    BulkGet,
    Withdraw,
    Suggest,
    AdoptSuggestion,
    DismissSuggestion,
    DecisionList,
    FollowUp,
    ReworkPreview,
    ReworkCreate,
    ContextApprove,
    ContextReconcile,
    RoundFinish,
    RoundSendResult,
    RoundSuccessor,
    RoundDelete,
    DeletionGet,
    ApprovedExamples,
];

impl Method {
    pub fn name(self) -> &'static str {
        match self {
            Decide => "media_decide",
            BulkPrepare => "media_bulk_prepare",
            BulkApply => "media_bulk_apply",
            BulkGet => "media_bulk_get",
            Withdraw => "media_decision_withdraw",
            Suggest => "media_suggest",
            AdoptSuggestion => "media_adopt_suggestion",
            DismissSuggestion => "media_suggestion_dismiss",
            DecisionList => "media_decision_list",
            FollowUp => "media_follow_up_record",
            ReworkPreview => "media_rework_preview",
            ReworkCreate => "media_rework_create",
            ContextApprove => "media_context_approve",
            ContextReconcile => "media_context_reconcile",
            RoundFinish => "media_round_finish",
            RoundSendResult => "media_round_send_result",
            RoundSuccessor => "media_round_successor",
            RoundDelete => "media_round_delete",
            DeletionGet => "media_round_deletion_get",
            ApprovedExamples => "media_approved_examples",
        }
    }

    pub fn read(self) -> bool {
        matches!(
            self,
            DecisionList | ReworkPreview | DeletionGet | ApprovedExamples | BulkGet
        )
    }

    pub fn worker(self) -> bool {
        matches!(
            self,
            Suggest
                | DecisionList
                | FollowUp
                | ReworkPreview
                | ReworkCreate
                | RoundFinish
                | RoundSuccessor
                | RoundDelete
                | DeletionGet
        )
    }

    pub fn owner(self) -> bool {
        !matches!(self, Suggest | FollowUp)
    }

    pub fn setting(self) -> bool {
        matches!(
            self,
            RoundFinish | RoundSuccessor | RoundDelete | ReworkCreate
        )
    }

    pub fn validate(self, args: &Value) -> Result<(), Rule> {
        let extra: &[&str] = match self {
            Decide => &[
                "items",
                "disposition",
                "winner_id",
                "none_fit",
                "note",
                "no_follow_up_reason",
            ],
            BulkPrepare => &[
                "items",
                "disposition",
                "winner_id",
                "none_fit",
                "note",
                "no_follow_up_reason",
                "supersedes_operation_id",
            ],
            BulkApply => &["operation_id", "chunk_id"],
            BulkGet => &["operation_id"],
            Suggest => &[
                "items",
                "disposition",
                "winner_id",
                "none_fit",
                "note",
                "no_follow_up_reason",
                "source",
            ],
            AdoptSuggestion => &["items", "suggestion_id"],
            Withdraw => &["items"],
            DismissSuggestion => &["suggestion_id"],
            DecisionList | DeletionGet => &["limit", "cursor"],
            FollowUp => &["items", "task_id", "reason"],
            ReworkPreview => &["items", "epic_id"],
            ReworkCreate => &["items", "epic_id", "preview_digest"],
            ContextApprove => &[
                "kind",
                "type_id",
                "body",
                "item_ids",
                "supersedes_id",
                "expected_project_revision",
                "context_id",
                "context_sha256",
                "expected_round_revision",
                "observed_context_token",
            ],
            ContextReconcile => &["attention_ids", "action", "reason"],
            RoundFinish => &[],
            RoundSendResult => &["expected_revision"],
            RoundSuccessor => &["source_round_id", "title", "items"],
            RoundDelete => &["reason"],
            ApprovedExamples => &["item_id", "examples", "expanded", "cursor"],
        };
        let manifest = matches!(
            self,
            Decide
                | Suggest
                | AdoptSuggestion
                | Withdraw
                | FollowUp
                | ReworkCreate
                | RoundFinish
                | RoundSuccessor
                | BulkPrepare
        );
        let context = manifest || self == ContextReconcile;
        let round_id = !matches!(self, ContextApprove | BulkGet | BulkApply | RoundSuccessor);
        if args.as_object().is_none_or(|args| {
            args.keys().any(|key| {
                !(extra.contains(&key.as_str())
                    || (round_id || self == ContextApprove) && key == "round_id"
                    || context
                        && matches!(key.as_str(), "expected_revision" | "observed_context_token")
                    || manifest && matches!(key.as_str(), "manifest_id" | "manifest_digest")
                    || self == RoundDelete && key == "expected_revision")
            })
        }) {
            return Err(INVALID);
        }
        if round_id {
            entity(&args["round_id"])?;
        }
        if self == ContextApprove {
            let bound = [
                "context_id",
                "context_sha256",
                "expected_round_revision",
                "observed_context_token",
            ];
            if bound.iter().any(|field| args.get(field).is_some())
                || (args["kind"] == "project" && args.get("round_id").is_some())
            {
                if args["kind"] != "project"
                    || args["expected_project_revision"]
                        .as_i64()
                        .is_none_or(|v| v <= 0)
                    || args["expected_round_revision"]
                        .as_i64()
                        .is_none_or(|v| v <= 0)
                {
                    return Err(INVALID);
                }
                entity(&args["round_id"])?;
                entity(&args["context_id"])?;
                text(&args["observed_context_token"], 512)?;
                let digest = args["context_sha256"].as_str().ok_or(INVALID)?;
                if digest.len() != 64
                    || !digest
                        .bytes()
                        .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
                {
                    return Err(INVALID);
                }
            }
        }
        if matches!(self, BulkGet | BulkApply) {
            entity(&args["operation_id"])?;
            if self == BulkApply {
                entity(&args["chunk_id"])?;
            }
        }
        if self == BulkPrepare {
            selected_all(args)?;
            if let Some(id) = args.get("supersedes_operation_id") {
                entity(id)?;
            }
        }
        if self == RoundSuccessor {
            entity(&args["source_round_id"])?;
            revision(args)?;
            text(&args["title"], 2000)?;
            let items = args["items"]
                .as_array()
                .filter(|rows| !rows.is_empty())
                .ok_or(INVALID)?;
            let mut ids = BTreeSet::new();
            for item in items {
                if !ids.insert(entity(&item["item_id"])?)
                    || item.as_object().is_none_or(|row| {
                        row.keys()
                            .any(|key| !matches!(key.as_str(), "item_id" | "carry_decision_id"))
                    })
                {
                    return Err(INVALID);
                }
                if let Some(id) = item.get("carry_decision_id")
                    && !id.is_null()
                {
                    entity(id)?;
                }
            }
        }
        if self == RoundDelete {
            revision(args)?;
            text(&args["reason"], 4000)?;
        }
        if self == RoundSendResult {
            revision(args)?;
        }
        Ok(())
    }
}

pub fn entity(value: &Value) -> Result<&str, Rule> {
    value
        .as_str()
        .filter(|id| crate::identity::identifier_valid(id))
        .ok_or(INVALID)
}

pub fn text(value: &Value, max: usize) -> Result<&str, Rule> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty() && text.chars().count() <= max)
        .ok_or(INVALID)
}

pub fn revision(args: &Value) -> Result<i64, Rule> {
    args["expected_revision"]
        .as_i64()
        .filter(|v| *v > 0)
        .ok_or(INVALID)
}

pub fn selected(args: &Value) -> Result<&[Value], Rule> {
    let items = selected_all(args)?;
    if items.len() > 200 {
        return Err(INVALID);
    }
    Ok(items)
}

pub fn selected_all(args: &Value) -> Result<&[Value], Rule> {
    let items = args["items"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or(INVALID)?;
    let mut ids = BTreeSet::new();
    for entry in items {
        if !ids.insert(entity(&entry["item_id"])?)
            || entry.as_object().is_none_or(|map| {
                map.keys().any(|field| {
                    !matches!(
                        field.as_str(),
                        "item_id"
                            | "expected_revision"
                            | "target_id"
                            | "review_basis_signature"
                            | "winner_id"
                            | "none_fit"
                    )
                })
            })
        {
            return Err(INVALID);
        }
        revision(entry)?;
        entity(&entry["target_id"])?;
        text(&entry["review_basis_signature"], 64)?;
    }
    Ok(items)
}

#[derive(Clone, Copy)]
pub struct Choice<'a> {
    pub disposition: &'a str,
    pub winner: Option<&'a str>,
    pub none_fit: bool,
}

impl<'a> Choice<'a> {
    pub fn check(input: &'a Value, entry: &'a Value, candidates: &[Value]) -> Result<Self, Rule> {
        let disposition = input["disposition"].as_str().ok_or(INVALID)?;
        if !matches!(
            disposition,
            "accepted" | "needs_look" | "changes_requested" | "excluded"
        ) {
            return Err(INVALID);
        }
        for field in ["note", "no_follow_up_reason"] {
            if input.get(field).is_some() || field == "note" && disposition == "excluded" {
                text(&input[field], 4000)?;
            }
        }
        let raw_winner = shared(input, entry, "winner_id")?;
        let winner = raw_winner.map(entity).transpose()?;
        let none_fit = shared(input, entry, "none_fit")?
            .map(|v| v.as_bool().ok_or(INVALID))
            .transpose()?
            .unwrap_or(false);
        match disposition {
            "accepted"
                if winner.is_some_and(|id| candidates.iter().any(|v| v == id)) && !none_fit => {}
            "changes_requested" if winner.is_none() && (candidates.len() <= 1 || none_fit) => {}
            "needs_look" | "excluded" if winner.is_none() && !none_fit => {}
            _ => return Err(INVALID),
        }
        Ok(Self {
            disposition,
            winner,
            none_fit,
        })
    }
}

fn shared<'a>(input: &'a Value, entry: &'a Value, key: &str) -> Result<Option<&'a Value>, Rule> {
    let common = input.get(key);
    let local = entry.get(key);
    if local.zip(common).is_some_and(|(a, b)| a != b) {
        return Err(INVALID);
    }
    Ok(local.or(common))
}
