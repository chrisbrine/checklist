//! Presentation only. A piece's index refers to the caller's unchanged originals
//! array, so labels and order cannot select a different download or version.
mod labels;
mod picture;

#[cfg(test)]
mod tests;

use labels::{Layout, candidate_names};
use picture::{Failure, Kind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Deserialize)]
struct Row {
    originals: Option<Vec<Original>>,
    review: Option<Review>,
    title: Option<String>,
    #[serde(default)]
    metadata: Value,
    #[serde(default)]
    layout: Layout,
    native_rate: Option<f64>,
}

#[derive(Deserialize)]
struct Review {
    candidates: Option<usize>,
    frame_rate: Option<f64>,
}

#[derive(Deserialize)]
struct Original {
    filename: String,
    candidate: Option<usize>,
    reference: Option<Reference>,
    take: Option<bool>,
    failure: Option<Failure>,
    #[serde(default)]
    host_supported: bool,
}

#[derive(Deserialize)]
struct Reference {
    place: usize,
    label: String,
}

#[derive(Default, Serialize)]
struct Display {
    main: Vec<Piece>,
    others: Vec<Piece>,
    rest: Vec<usize>,
    is_still: bool,
    label: Option<String>,
    frame_rate: Option<f64>,
    reason: Option<&'static str>,
}

#[derive(Serialize)]
struct Piece {
    index: Option<usize>,
    label: String,
    kind: Option<Kind>,
    reason: Option<&'static str>,
}

struct File<'a> {
    index: usize,
    original: &'a Original,
    name: String,
    reference: Option<&'a Reference>,
    kind: Option<Kind>,
    reason: Option<&'static str>,
}

impl File<'_> {
    fn piece(&self, label: &str) -> Piece {
        Piece {
            index: Some(self.index),
            label: label.to_owned(),
            kind: self.kind,
            // Load and playback errors belong to the already chosen slot.
            reason: self
                .original
                .failure
                .as_ref()
                .map(|e| e.message(self.kind))
                .or(self.reason),
        }
    }

    fn is_take(&self, shown: &BTreeSet<Option<usize>>) -> bool {
        self.reference.is_none()
            && (self.reason.is_none()
                || self
                    .original
                    .take
                    .unwrap_or_else(|| !shown.contains(&self.original.candidate)))
    }
}

/// JSON input is a projected row (originals, review, title) with optional
/// metadata, layout, native_rate and per-file failure or host_supported.
/// Pass NFC display filenames. Return main/others pieces and rest indices.
pub fn display(row: &str) -> Result<String, &'static str> {
    if row.len() > 4 * 1024 * 1024 {
        return Err("Media row too large");
    }
    let row: Row =
        checklist_domain::json_input::decode(row.as_bytes()).map_err(|_| "Invalid media row")?;
    let originals = row.originals.as_deref().unwrap_or_default();
    let mut output = Display {
        label: labels::take(&row.metadata).or(row.title),
        frame_rate: row
            .layout
            .rate(&row.metadata, row.review.as_ref(), row.native_rate),
        reason: match row.originals.as_deref() {
            None => Some("Media preview unavailable or not granted for this project."),
            Some([]) => Some("No originals are available for this review target."),
            _ => None,
        },
        ..Display::default()
    };
    let mut files: Vec<_> = originals
        .iter()
        .enumerate()
        .map(|(index, original)| {
            let (kind, reason) = picture::classify(original);
            File {
                index,
                original,
                kind,
                reason,
                name: String::new(),
                reference: original.reference.as_ref(),
            }
        })
        .collect();
    output.is_still = !files.is_empty() && files.iter().all(|f| f.kind == Some(Kind::Image));
    if let Some(review) = row.review {
        candidate_names(&mut files, review.candidates);
        if output.is_still {
            files.sort_by(|a, b| a.name.cmp(&b.name));
        }
        arrange(&mut output, files);
    } else {
        legacy(&mut output, files);
    }
    serde_json::to_string(&output).map_err(|_| "Invalid media display")
}

fn arrange(output: &mut Display, mut files: Vec<File>) {
    if !files
        .iter()
        .any(|f| f.reference.is_none() && f.original.take == Some(true))
    {
        for file in files.iter_mut().filter(|f| f.original.take == Some(true)) {
            file.reference = None;
        }
    }
    let mut references: Vec<_> = files
        .iter()
        .filter_map(|file| {
            let slot = file.reference?;
            file.kind
                .map(|kind| (slot.place, file.index, kind, file.piece(&slot.label)))
        })
        .collect();
    references.sort_by_key(|(place, index, ..)| (*place, *index));
    let compared = references
        .iter()
        .position(|entry| entry.2 == Kind::Video)
        .unwrap_or(0);
    let default = if references.is_empty() {
        "Take"
    } else {
        "New take"
    };
    takes(output, &files, default);
    for (at, (_, _, _, piece)) in references.into_iter().enumerate() {
        if at == compared {
            output.main.push(piece);
        } else {
            output.others.push(piece);
        }
    }
}

// Older rows without review metadata use filenames and have no slot hints.
fn legacy(output: &mut Display, mut files: Vec<File>) {
    files.sort_by_key(|f| {
        (
            f.reason.is_some(),
            f.reason.is_none() && f.kind != Some(Kind::Video),
        )
    });
    for file in files {
        let piece = file.piece(&file.original.filename);
        if output.main.len() < 2 || file.reason.is_some() {
            output.main.push(piece);
        } else {
            output.others.push(piece);
        }
    }
}

fn takes(output: &mut Display, files: &[File], default: &str) {
    let shown = files
        .iter()
        .filter(|f| f.reference.is_none() && f.reason.is_none())
        .map(|f| f.original.candidate)
        .collect();
    for file in files {
        let label = if file.name.is_empty() {
            default
        } else {
            &file.name
        };
        if file.is_take(&shown) {
            output.main.push(file.piece(label));
        } else if file.reference.is_none() || file.kind.is_none() {
            output.rest.push(file.index);
        }
    }
    if output.main.is_empty() && !files.is_empty() {
        output.main.push(Piece {
            index: None,
            label: "New take".into(),
            kind: None,
            reason: Some("This item came without a separate file of the new take."),
        });
    }
}
