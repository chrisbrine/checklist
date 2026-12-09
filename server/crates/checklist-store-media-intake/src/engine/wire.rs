use checklist_domain::media_intake::{
    DEFAULT_PAGE, INVALID, MAX_CAPTURE, MAX_PAGE, MAX_ROWS, Method, Rule,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

pub(super) fn validate(method: Method, args: &Value) -> Result<(), Rule> {
    let object = args.as_object().ok_or(INVALID)?;
    if object.keys().any(|key| {
        !(method.fields().contains(&key.as_str())
            || key == "if_match" && method.fields().contains(&"expected_revision"))
    }) {
        return Err(INVALID);
    }
    let id_key = match method {
        Method::Preview | Method::PublicationPreview | Method::Publish => "round_id",
        _ => "intake_id",
    };
    entity(&args[id_key])?;
    match method {
        Method::Preview => {
            super::mapping::Input::of(args)?;
        }
        Method::Get | Method::PublicationPreview => validate_read(args)?,
        Method::Revise => {
            revision(args)?;
            if args
                .get("resolutions")
                .is_some_and(|r| r.as_array().is_none_or(|r| r.len() > MAX_ROWS))
            {
                return Err(INVALID);
            }
        }
        Method::Confirm => {
            revision(args)?;
            entity(&args["plan_id"])?;
            text(&args["plan_digest"], 64)?;
        }
        Method::Capture => {
            revision(args)?;
            entity(&args["plan_id"])?;
            row_ids(args)?;
        }
        Method::Publish => {
            revision(args)?;
            text(&args["observed_context_token"], 1024)?;
            match (args.get("items"), args.get("selection")) {
                (Some(_), None) => {
                    selections(args)?;
                }
                (None, Some(selection)) => {
                    publication_selection(selection)?;
                }
                _ => return Err(INVALID),
            }
        }
    }
    Ok(())
}

fn validate_read(args: &Value) -> Result<(), Rule> {
    if args.get("selection_items").is_some() {
        if args.get("limit").is_some() || args.get("cursor").is_some() {
            return Err(INVALID);
        }
        if selection_entries(&args["selection_items"])?.len() > MAX_PAGE {
            return Err(INVALID);
        }
        if let Some(cursor) = args.get("selection_cursor") {
            text(cursor, 1024)?;
        }
        return Ok(());
    }
    if args.get("selection_cursor").is_some() {
        return Err(INVALID);
    }
    page_limit(args)?;
    if let Some(cursor) = args.get("cursor") {
        text(cursor, 1024)?;
    }
    Ok(())
}

pub(super) fn text(value: &Value, max: usize) -> Result<&str, Rule> {
    value
        .as_str()
        .filter(|s| s.len() <= max && !s.trim().is_empty() && !s.contains('\0'))
        .ok_or(INVALID)
}

pub(super) fn entity(value: &Value) -> Result<&str, Rule> {
    value
        .as_str()
        .filter(|s| checklist_domain::identity::identifier_valid(s))
        .ok_or(INVALID)
}

pub(super) fn revision(args: &Value) -> Result<i64, Rule> {
    args["expected_revision"]
        .as_i64()
        .filter(|r| (1..=9_007_199_254_740_991).contains(r))
        .ok_or("REVISION_REQUIRED")
}

pub(super) fn page_limit(args: &Value) -> Result<usize, Rule> {
    match args.get("limit") {
        None => Ok(DEFAULT_PAGE),
        Some(limit) => limit
            .as_u64()
            .filter(|n| (1..=MAX_PAGE as u64).contains(n))
            .map(|n| n as usize)
            .ok_or(INVALID),
    }
}

pub(super) fn row_ids(args: &Value) -> Result<Vec<&str>, Rule> {
    let ids = args["row_ids"]
        .as_array()
        .filter(|ids| (1..=MAX_CAPTURE).contains(&ids.len()))
        .ok_or(INVALID)?;
    let ids = ids.iter().map(entity).collect::<Result<Vec<_>, _>>()?;
    if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err(INVALID);
    }
    Ok(ids)
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    pub item_id: String,
    pub expected_revision: i64,
    pub target_id: String,
    pub review_basis_signature: String,
}

pub(super) fn selections(args: &Value) -> Result<Vec<Selection>, Rule> {
    selection_entries(&args["items"])
}

pub(super) fn selection_entries(value: &Value) -> Result<Vec<Selection>, Rule> {
    let items = value
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or(INVALID)?;
    let mut unique = BTreeSet::new();
    let mut result = Vec::new();
    for item in items {
        let id = entity(&item["item_id"])?;
        entity(&item["target_id"])?;
        revision(item)?;
        text(&item["review_basis_signature"], 64)?;
        if !unique.insert(id) {
            return Err(INVALID);
        }
        result.push(serde_json::from_value(item.clone()).map_err(|_| INVALID)?);
    }
    Ok(result)
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum PublicationSelection {
    Complete {
        item_count: u64,
        digest: String,
        window: Option<String>,
    },
    Staged {
        staged: String,
    },
}

pub(super) fn publication_selection(value: &Value) -> Result<PublicationSelection, Rule> {
    let selection = serde_json::from_value(value.clone()).map_err(|_| INVALID)?;
    let valid_token = |token: &str| {
        !token.is_empty()
            && token.len() <= 1024
            && token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    };
    match &selection {
        PublicationSelection::Staged { staged } if valid_token(staged) => Ok(selection),
        PublicationSelection::Complete {
            item_count,
            digest,
            window,
        } if *item_count > 0
            && digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && window.as_deref().is_none_or(valid_token) =>
        {
            Ok(selection)
        }
        _ => Err(INVALID),
    }
}

#[cfg(test)]
mod exclusive_choice_tests {
    use super::{Method, validate};
    use serde_json::{Value, json};

    const ROUND: &str = "0b5f1f9e-3a0c-4f43-9d3b-6c1b8f7e2a10";

    fn with(method: Method, base: Value, choices: &[(&str, Value)]) -> bool {
        let mut args = base;
        for (key, value) in choices {
            args[*key] = value.clone();
        }
        validate(method, &args).is_ok()
    }

    #[test]
    fn preview_takes_exactly_one_of_sources_text_or_tsv() {
        let base = json!({"round_id": ROUND});
        let text = ("text", json!("one"));
        let tsv = ("tsv", json!("name\none"));
        assert!(with(
            Method::Preview,
            base.clone(),
            std::slice::from_ref(&text)
        ));
        assert!(!with(Method::Preview, base.clone(), &[]));
        assert!(!with(
            Method::Preview,
            base.clone(),
            &[text.clone(), tsv.clone()]
        ));
        let sources = ("sources", json!([{"object_id": ROUND}]));
        assert!(!with(Method::Preview, base, &[text, sources]));
    }

    #[test]
    fn publish_takes_exactly_one_of_items_or_selection() {
        let base =
            json!({"round_id": ROUND, "expected_revision": 1, "observed_context_token": "t"});
        let selection = ("selection", json!({"staged": "s"}));
        let items = ("items", json!([]));
        assert!(with(
            Method::Publish,
            base.clone(),
            std::slice::from_ref(&selection)
        ));
        assert!(!with(Method::Publish, base.clone(), &[]));
        assert!(!with(Method::Publish, base, &[selection, items]));
    }
}
