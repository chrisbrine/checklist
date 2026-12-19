//! Body token hashes kept in `retention_record_proofs` (migration 070234). A
//! change to these rules needs a new `EXTRACTION_VERSION`.

use checklist_domain::identity::Digest;
use std::collections::{HashMap, HashSet};

/// The token bound of the structural index (`epic_incoming_refs`).
const MAX_TOKEN: usize = 512;

/// A decoded string of `MAX_TOKEN` bytes can take six encoded bytes per byte.
pub const COLLECT_LIMIT: usize = 2 + 6 * MAX_TOKEN;

/// The first eight bytes of the token's SHA-256, big-endian.
pub fn token_hash(token: &str) -> i64 {
    let mut prefix = [0; 8];
    prefix.copy_from_slice(&Digest::hash(token.as_bytes()).as_bytes()[..8]);
    i64::from_be_bytes(prefix)
}

pub fn collects(token: &str) -> bool {
    (1..=MAX_TOKEN).contains(&token.len())
}

/// The plan's targets split by whether a stored token hash can answer them.
pub struct TargetHashes<'a> {
    by_hash: HashMap<i64, Vec<&'a str>>,
    /// Targets outside the extracted domain; a body that may hold one is
    /// always scanned exactly.
    uncovered: Vec<&'a str>,
}

impl<'a> TargetHashes<'a> {
    pub fn new(targets: &HashSet<&'a str>) -> Self {
        let (covered, uncovered): (Vec<&'a str>, Vec<&'a str>) =
            targets.iter().copied().partition(|target| collects(target));
        let mut by_hash = HashMap::<i64, Vec<&'a str>>::new();
        for target in covered {
            by_hash.entry(token_hash(target)).or_default().push(target);
        }
        Self { by_hash, uncovered }
    }

    pub fn hashes(&self) -> Vec<i64> {
        self.by_hash.keys().copied().collect()
    }

    /// The targets a body may hold, given the stored hashes it holds.
    pub fn candidates<'s>(&'s self, hits: &'s [i64]) -> impl Iterator<Item = &'a str> + 's {
        hits.iter()
            .filter_map(|hash| self.by_hash.get(hash))
            .flatten()
            .chain(&self.uncovered)
            .copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_and_empty_targets_stay_uncovered() {
        let long = "x".repeat(MAX_TOKEN + 1);
        let edge = "y".repeat(MAX_TOKEN);
        let targets = HashSet::from(["", "id-1", long.as_str(), edge.as_str()]);
        let hashes = TargetHashes::new(&targets);
        let mut uncovered = hashes.uncovered.clone();
        uncovered.sort_unstable();
        assert_eq!(uncovered, ["", long.as_str()]);
        let hit = [token_hash("id-1")];
        let mut candidates: Vec<_> = hashes.candidates(&hit).collect();
        candidates.sort_unstable();
        assert_eq!(candidates, ["", "id-1", long.as_str()]);
        assert!(hashes.candidates(&[]).all(|token| !collects(token)));
    }

    #[test]
    fn hash_is_the_sha256_prefix() {
        // SHA-256("abc") begins ba7816bf8f01cfea.
        assert_eq!(
            token_hash("abc"),
            i64::from_be_bytes(0xba78_16bf_8f01_cfea_u64.to_be_bytes())
        );
    }
}
