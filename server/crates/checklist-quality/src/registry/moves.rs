use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;

use super::{Index, Key};
use crate::{Result, toml_fragments};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveFile {
    #[serde(rename = "move")]
    moves: Vec<Move>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Move {
    rule: String,
    from: String,
    to: String,
}

#[derive(Default)]
pub(super) struct Moves(Vec<Move>);

impl Moves {
    pub(super) fn load(path: &Path) -> Result<Self> {
        let files: Vec<MoveFile> = toml_fragments(path)?;
        let moves = Self(files.into_iter().flat_map(|file| file.moves).collect());
        moves.validate()?;
        Ok(moves)
    }

    fn validate(&self) -> Result<()> {
        validate_moves(&self.0)
    }

    pub(super) fn added_key_issues(&self, old: &Index<'_>, new: &Index<'_>) -> Vec<String> {
        collect_added_key_issues(&self.0, old, new)
    }
}

fn validate_moves(moves: &[Move]) -> Result<()> {
    let mut sources = BTreeSet::new();
    let mut destinations = BTreeSet::new();
    for entry in moves {
        let from = (entry.rule.as_str(), entry.from.as_str());
        let to = (entry.rule.as_str(), entry.to.as_str());
        if [from.0, from.1, to.1]
            .iter()
            .any(|value| value.trim().is_empty())
            || from == to
            || !sources.insert(from)
            || !destinations.insert(to)
        {
            return Err(format!(
                "invalid or duplicate baseline move: {} {} -> {}",
                from.0, from.1, to.1
            )
            .into());
        }
    }
    Ok(())
}

fn collect_added_key_issues(moves: &[Move], old: &Index<'_>, new: &Index<'_>) -> Vec<String> {
    let sources: BTreeMap<Key<'_>, _> = moves
        .iter()
        .map(|entry| {
            (
                (entry.rule.as_str(), entry.to.as_str()),
                entry.from.as_str(),
            )
        })
        .collect();
    new.iter()
        .filter(|(key, _)| !old.contains_key(*key))
        .filter_map(|(&(rule, subject), entry)| {
            let source = sources.get(&(rule, subject)).map(|source| (rule, *source));
            let prior = source
                .filter(|key| !new.contains_key(key))
                .and_then(|key| old.get(&key));
            match prior {
                Some(prior) if entry.cap > prior.cap => Some(format!(
                    "moved baseline cap grew: {rule} {subject} ({} > {})",
                    entry.cap, prior.cap
                )),
                Some(prior) if entry.origin != prior.origin => {
                    Some(format!("moved baseline origin changed: {rule} {subject}"))
                }
                Some(_) => None,
                None => Some(format!("new baseline entry: {rule} {subject}")),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{MoveFile, Moves};
    use crate::Finding;
    use crate::registry::{Entry, Registry, index, ratchet};

    type Row<'a> = (&'a str, &'a str, usize);

    fn registry(rows: &[Row<'_>]) -> Registry {
        Registry {
            entries: rows
                .iter()
                .map(|(rule, subject, cap)| Entry::from(&Finding::new(rule, *subject, *cap, 0)))
                .collect(),
        }
    }

    fn moves() -> Moves {
        Moves(
            toml::from_str::<MoveFile>(
                "[[move]]\nfrom = 'a'\nto = 'b'\nrule = 'source-file-lines'",
            )
            .unwrap()
            .moves,
        )
    }

    #[test]
    fn moved_key_can_keep_or_shrink_its_cap_once() {
        let rule = "source-file-lines";
        let old = registry(&[(rule, "a", 550)]);
        let old = index(&old, false).unwrap();
        let cases: &[(&[Row<'_>], bool)] = &[
            (&[(rule, "b", 550)], true),
            (&[(rule, "b", 520)], true),
            (&[(rule, "b", 551)], false),
            (&[(rule, "a", 510), (rule, "b", 520)], false),
            (&[(rule, "unmapped", 520)], false),
            (&[("test-file-lines", "b", 520)], false),
        ];
        for (rows, accepted) in cases {
            let new = registry(rows);
            assert_eq!(
                ratchet(&old, &index(&new, false).unwrap(), &moves()).is_empty(),
                *accepted
            );
        }
    }

    #[test]
    fn refuses_duplicate_sources_destinations_and_identity_moves() {
        for (from, to) in [("a", "c"), ("c", "b"), ("c", "c")] {
            let mut entries = moves();
            entries.0.push(super::Move {
                rule: "source-file-lines".into(),
                from: from.into(),
                to: to.into(),
            });
            assert!(entries.validate().is_err());
        }
    }
}
