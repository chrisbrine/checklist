use super::{File, Kind, Review};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Deserialize)]
pub(super) struct Layout {
    frame_rate_field_id: Option<String>,
    frame_rate: Option<Value>,
}

impl Layout {
    pub(super) fn rate(
        &self,
        metadata: &Value,
        review: Option<&Review>,
        native: Option<f64>,
    ) -> Option<f64> {
        let field = self.frame_rate_field_id.as_deref().unwrap_or("frame_rate");
        let stated = [
            metadata.get(field).and_then(number),
            self.frame_rate.as_ref().and_then(number),
            review.and_then(|review| review.frame_rate),
        ];
        stated
            .into_iter()
            .flatten()
            .find(|rate| (1.0..=240.0).contains(rate))
            .or_else(|| {
                native
                    .filter(|rate| rate.is_finite())
                    .map(|rate| rate.clamp(1.0, 240.0))
            })
    }
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

fn words(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.to_owned(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    let text = text
        .split(|c: char| c == '_' || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = text.chars();
    Some(chars.next()?.to_uppercase().chain(chars).collect())
}

fn direction(text: &str) -> &str {
    let letters: String = text.chars().filter(|c| c.is_alphabetic()).collect();
    match letters.to_uppercase().as_str() {
        "N" => "North",
        "NE" => "North-east",
        "E" => "East",
        "SE" => "South-east",
        "S" => "South",
        "SW" => "South-west",
        "W" => "West",
        "NW" => "North-west",
        _ => text,
    }
}

pub(super) fn take(metadata: &Value) -> Option<String> {
    let [character, action, facing, take] =
        ["character", "animation_label", "direction", "take"].map(|field| words(&metadata[field]));
    if character.is_none() && action.is_none() && facing.is_none() && take.is_none() {
        return None;
    }
    let take = match take {
        Some(value) if value.to_lowercase().starts_with("take") => value,
        Some(value) => format!("Take {value}"),
        None => "Take not set".into(),
    };
    Some(
        [
            character.as_deref().unwrap_or("Character not set"),
            action.as_deref().unwrap_or("Action not set"),
            facing
                .as_deref()
                .map(direction)
                .unwrap_or("Direction not set"),
            &take,
        ]
        .join(" · "),
    )
}

fn plain<'a>(file: &File<'a>) -> Option<&'a str> {
    let (name, _) = file.original.filename.rsplit_once('.')?;
    (file.kind == Some(Kind::Image)
        && name.contains(' ')
        && name.chars().count() <= 40
        && name.chars().all(|c| c == ' ' || c.is_alphabetic()))
    .then_some(name)
}

fn names<'a>(files: &[File<'a>], count: usize) -> Option<BTreeMap<usize, &'a str>> {
    let mut names = BTreeMap::new();
    let mut unique = BTreeSet::new();
    for file in files.iter().filter(|file| file.reference.is_none()) {
        let place = file.original.candidate?;
        let name = plain(file)?;
        if !(1..=count).contains(&place)
            || !unique.insert(name.to_lowercase())
            || names.insert(place, name).is_some()
        {
            return None;
        }
    }
    (names.len() == count).then_some(names)
}

pub(super) fn candidate_names(files: &mut [File], count: Option<usize>) {
    let count = count
        .or_else(|| files.iter().filter_map(|f| f.original.candidate).max())
        .unwrap_or(0);
    // An only candidate is no choice, so it keeps the plain name of a take.
    if count < 2 {
        return;
    }
    let labels = names(files, count).unwrap_or_default();
    for file in files {
        if let Some(place) = file.original.candidate.filter(|n| *n > 0) {
            file.name = labels
                .get(&place)
                .map_or_else(|| format!("Candidate {place}"), |name| name.to_string());
        }
    }
}
