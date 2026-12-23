//! What a decision or suggestion chooses for one review item, and which field refuses it.

use super::{entity, text};
use serde_json::Value;

#[derive(Clone, Copy)]
pub struct Choice<'a> {
    pub disposition: &'a str,
    pub winner: Option<&'a str>,
    pub none_fit: bool,
}

/// The field that refuses a choice, and why.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Refusal {
    pub field: &'static str,
    pub reason: &'static str,
}

fn refusal(field: &'static str, reason: &'static str) -> Refusal {
    Refusal { field, reason }
}

impl<'a> Choice<'a> {
    /// `only` is the candidate that an accepted choice means when it names none.
    pub fn check(
        input: &'a Value,
        entry: &'a Value,
        candidates: &[Value],
        only: Option<&'a str>,
    ) -> Result<Self, Refusal> {
        let disposition = input["disposition"]
            .as_str()
            .filter(|name| {
                matches!(
                    *name,
                    "accepted" | "needs_look" | "changes_requested" | "excluded"
                )
            })
            .ok_or(refusal("disposition", "invalid"))?;
        check_texts(input, disposition)?;
        let named = shared(input, entry, "winner_id")?
            .map(entity)
            .transpose()
            .map_err(|_| refusal("winner_id", "invalid"))?;
        let none_fit = match shared(input, entry, "none_fit")? {
            None => false,
            Some(value) => value.as_bool().ok_or(refusal("none_fit", "invalid"))?,
        };
        let meant = only.filter(|_| disposition == "accepted" && !none_fit);
        let winner = named.or(meant);
        check_selection(disposition, winner, none_fit, candidates)?;
        Ok(Self {
            disposition,
            winner,
            none_fit,
        })
    }
}

fn check_texts(input: &Value, disposition: &str) -> Result<(), Refusal> {
    for field in ["note", "no_follow_up_reason"] {
        match input.get(field) {
            None if field == "note" && disposition == "excluded" => {
                return Err(refusal(field, "required"));
            }
            None => {}
            Some(value) => {
                text(value, 4000).map_err(|_| refusal(field, "invalid"))?;
            }
        }
    }
    Ok(())
}

fn check_selection(
    disposition: &str,
    winner: Option<&str>,
    none_fit: bool,
    candidates: &[Value],
) -> Result<(), Refusal> {
    if disposition == "accepted" {
        return check_accepted(winner, none_fit, candidates);
    }
    let refused = match (disposition, none_fit) {
        _ if winner.is_some() => refusal("winner_id", "not_allowed"),
        ("changes_requested", false) if candidates.len() > 1 => refusal("none_fit", "required"),
        ("needs_look" | "excluded", true) => refusal("none_fit", "not_allowed"),
        _ => return Ok(()),
    };
    Err(refused)
}

fn check_accepted(
    winner: Option<&str>,
    none_fit: bool,
    candidates: &[Value],
) -> Result<(), Refusal> {
    let refused = match winner {
        _ if none_fit => refusal("none_fit", "not_allowed"),
        None => refusal("winner_id", "required"),
        Some(id) if candidates.iter().any(|v| v == id) => return Ok(()),
        Some(_) => refusal("winner_id", "not_a_candidate"),
    };
    Err(refused)
}

fn shared<'a>(
    input: &'a Value,
    entry: &'a Value,
    key: &'static str,
) -> Result<Option<&'a Value>, Refusal> {
    let common = input.get(key);
    let local = entry.get(key);
    if local.zip(common).is_some_and(|(a, b)| a != b) {
        return Err(refusal(key, "conflicting"));
    }
    Ok(local.or(common))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn check<'a>(
        input: &'a Value,
        entry: &'a Value,
        takes: usize,
        only: Option<&'a str>,
    ) -> Result<(Option<&'a str>, bool), (&'static str, &'static str)> {
        let candidates: Vec<Value> = ["one", "two"][..takes].iter().map(|v| json!(v)).collect();
        Choice::check(input, entry, &candidates, only)
            .map(|choice| (choice.winner, choice.none_fit))
            .map_err(|refused| (refused.field, refused.reason))
    }

    #[test]
    fn an_accepted_choice_without_a_winner_means_the_only_candidate() {
        let accepted = json!({"disposition":"accepted"});
        let empty = json!({});
        assert_eq!(
            check(&accepted, &empty, 1, Some("one")),
            Ok((Some("one"), false))
        );
        // The owner's decision passes no such candidate and stays strict.
        assert_eq!(
            check(&accepted, &empty, 1, None),
            Err(("winner_id", "required"))
        );
        let named = json!({"winner_id":"two"});
        assert_eq!(check(&accepted, &named, 2, None), Ok((Some("two"), false)));
        assert_eq!(
            check(&accepted, &named, 1, Some("one")),
            Err(("winner_id", "not_a_candidate"))
        );
        for disposition in ["needs_look", "changes_requested"] {
            let flag = json!({"disposition":disposition});
            assert_eq!(check(&flag, &empty, 1, Some("one")), Ok((None, false)));
        }
    }

    /// Each case: the input, its entry, the number of takes, the field and the reason.
    fn refuses(cases: &[(&str, &str, usize, &str, &str)]) {
        for (input, entry, takes, field, reason) in cases {
            let read = |text: &str| serde_json::from_str::<Value>(text).unwrap();
            let refused = check(&read(input), &read(entry), *takes, None).map(|_| ());
            assert_eq!(refused, Err((*field, *reason)), "{input} {entry}");
        }
    }

    const LIKED: &str = r#"{"disposition":"liked"}"#;
    const ACCEPTED: &str = r#"{"disposition":"accepted"}"#;
    const ACCEPTED_ONE: &str = r#"{"disposition":"accepted","winner_id":"one"}"#;
    const ACCEPTED_NONE: &str = r#"{"disposition":"accepted","none_fit":true}"#;
    const CHANGES: &str = r#"{"disposition":"changes_requested"}"#;
    const CHANGES_NONE: &str = r#"{"disposition":"changes_requested","none_fit":true}"#;
    const LOOK: &str = r#"{"disposition":"needs_look"}"#;
    const LOOK_BLANK: &str = r#"{"disposition":"needs_look","note":" "}"#;
    const EXCLUDED: &str = r#"{"disposition":"excluded"}"#;
    const ONE: &str = r#"{"winner_id":"one"}"#;
    const TWO: &str = r#"{"winner_id":"two"}"#;

    #[test]
    fn a_refused_choice_names_its_field() {
        refuses(&[
            ("{}", "{}", 1, "disposition", "invalid"),
            (LIKED, "{}", 1, "disposition", "invalid"),
            (ACCEPTED, "{}", 2, "winner_id", "required"),
            (ACCEPTED, r#"{"winner_id":null}"#, 1, "winner_id", "invalid"),
            (ACCEPTED_ONE, TWO, 2, "winner_id", "conflicting"),
            (ACCEPTED_NONE, ONE, 1, "none_fit", "not_allowed"),
            (CHANGES, "{}", 2, "none_fit", "required"),
            (CHANGES_NONE, ONE, 2, "winner_id", "not_allowed"),
            (LOOK, ONE, 1, "winner_id", "not_allowed"),
            (LOOK, r#"{"none_fit":"yes"}"#, 1, "none_fit", "invalid"),
            (LOOK, r#"{"none_fit":true}"#, 1, "none_fit", "not_allowed"),
            (EXCLUDED, "{}", 1, "note", "required"),
            (LOOK_BLANK, "{}", 1, "note", "invalid"),
        ]);
        let excluded = json!({"disposition":"excluded","note":"Wrong scene"});
        assert_eq!(check(&excluded, &json!({}), 2, None), Ok((None, false)));
    }
}
