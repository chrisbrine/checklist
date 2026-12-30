use std::collections::HashMap;
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};

use crate::Finding;
use crate::lexical::fingerprint;
use crate::tree::Tree;

const WINDOW: usize = 20;
const BASE: u64 = 0x1_0000_01b3;
type Lines<'a> = &'a [(usize, String)];

#[derive(Clone, Copy)]
struct Location {
    file: usize,
    start: usize,
}

pub(crate) fn findings(tree: &Tree) -> Vec<Finding> {
    let sources: Vec<_> = tree
        .files
        .iter()
        .map(|(path, file)| (path.as_str(), file.code.normalized.as_slice()))
        .collect();
    duplicates(&sources)
}

fn duplicates(sources: &[(&str, Lines<'_>)]) -> Vec<Finding> {
    let mut seen: HashMap<u64, Vec<Location>> = HashMap::new();
    let mut results = Vec::new();
    let mut occurrences = HashMap::new();
    for (file, &(_, lines)) in sources.iter().enumerate() {
        for (start, hash) in windows(lines).enumerate() {
            let location = Location { file, start };
            let earlier = seen.entry(hash).or_default();
            push_window_duplicates(sources, earlier, location, &mut occurrences, &mut results);
            earlier.push(location);
        }
    }
    results
}

fn push_window_duplicates(
    sources: &[(&str, Lines<'_>)],
    earlier: &[Location],
    location: Location,
    occurrences: &mut HashMap<String, usize>,
    results: &mut Vec<Finding>,
) {
    for mut finding in earlier
        .iter()
        .filter_map(|&previous| copied(sources, previous, location))
    {
        let occurrence = occurrences.entry(finding.subject.clone()).or_insert(0);
        *occurrence += 1;
        finding.subject.push_str(&format!("#{occurrence}"));
        results.push(finding);
    }
}

fn windows(lines: Lines<'_>) -> impl Iterator<Item = u64> {
    let hasher = BuildHasherDefault::<DefaultHasher>::default();
    let hashes: Vec<_> = lines
        .iter()
        .map(|(_, line)| hasher.hash_one(line))
        .collect();
    let base_power = BASE.wrapping_pow(WINDOW as u32);
    let mut hash = 0_u64;
    (0..hashes.len()).filter_map(move |index| {
        hash = hash.wrapping_mul(BASE).wrapping_add(hashes[index]);
        if index >= WINDOW {
            hash = hash.wrapping_sub(base_power.wrapping_mul(hashes[index - WINDOW]));
        }
        (index + 1 >= WINDOW).then_some(hash)
    })
}

fn copied(sources: &[(&str, Lines<'_>)], a: Location, b: Location) -> Option<Finding> {
    let (a_path, left) = sources[a.file];
    let (b_path, right) = sources[b.file];
    let bound = if a.file == b.file {
        b.start - a.start
    } else {
        usize::MAX
    };
    if bound < WINDOW || has_predecessor(left, a.start, right, b.start, bound) {
        return None;
    }
    let count = left[a.start..]
        .iter()
        .zip(&right[b.start..])
        .take(bound)
        .take_while(|((_, a), (_, b))| a == b)
        .count();
    if count < WINDOW {
        return None;
    }
    let context = [
        before(left, a.start),
        after(left, a.start + count),
        before(right, b.start),
        after(right, b.start + count),
    ];
    let tag = fingerprint(context);
    let subject = format!("{a_path} + {b_path}::{tag}");
    Some(Finding::new("copied-block", subject, count, WINDOW - 1).at(b_path, right[b.start].0))
}

fn before(lines: Lines<'_>, start: usize) -> &str {
    start.checked_sub(1).map_or("", |start| after(lines, start))
}

fn after(lines: Lines<'_>, end: usize) -> &str {
    lines.get(end).map_or("", |(_, line)| line)
}

fn has_predecessor(left: Lines<'_>, a: usize, right: Lines<'_>, b: usize, bound: usize) -> bool {
    bound > WINDOW && a > 0 && b > 0 && left[a - 1].1 == right[b - 1].1
}

#[cfg(test)]
mod tests {
    use super::duplicates;
    use crate::lexical::{Language, scan};

    #[test]
    fn reports_maximal_copies_at_twenty_lines_after_normalization() {
        let lines: String = (1..=22)
            .map(|n| format!("let value_{n} = {n};\n"))
            .collect();
        let original = scan(&lines, Language::Rust);
        let formatted = scan(&lines.replace(";\n", "; // ignored\n"), Language::Rust);
        let sources = [
            ("a", original.normalized.as_slice()),
            ("b", formatted.normalized.as_slice()),
        ];
        let findings = duplicates(&sources);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].value, 22);
        assert!(
            duplicates(&[
                ("a", &original.normalized[..19]),
                ("b", &formatted.normalized[..19])
            ])
            .is_empty()
        );
    }

    #[test]
    fn copy_key_survives_shrinking_and_does_not_merge_tokens() {
        let lines: String = (0..21).map(|n| format!("let mut x{n} = {n};\n")).collect();
        let source = scan(&lines, Language::Rust);
        let different = scan(&lines.replace("mut x", "mutx"), Language::Rust);
        let keep = |left, right| duplicates(&[("left", left), ("right", right)]);
        let full = keep(&source.normalized, &source.normalized);
        let smaller = keep(&source.normalized[1..], &source.normalized[1..]);
        assert_eq!(full[0].subject, smaller[0].subject);
        assert!(keep(&source.normalized, &different.normalized).is_empty());
    }

    #[test]
    fn finds_two_non_overlapping_copies_in_one_file() {
        let lines: String = (0..20).map(|n| format!("x({n});\n")).collect();
        let content = scan(&format!("{lines}x(99);\n{lines}"), Language::Rust);
        assert_eq!(duplicates(&[("same", &content.normalized)]).len(), 1);
    }
}
