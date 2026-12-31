//! Ticket file pointers affect proof costs independently of ownership.
//! All edges still reach the digest and transitive sharing check.
use std::collections::HashSet;

#[derive(Default)]
pub struct TicketPointers {
    pub ignored: HashSet<String>,
    files: HashSet<String>,
}

impl TicketPointers {
    pub fn insert(&mut self, source: String, file: bool, ignored: bool) {
        if ignored {
            self.ignored.insert(source.clone());
        }
        if file {
            self.files.insert(source);
        }
    }

    pub fn budget<'a>(&'a self, project: &'a str, limit: i64) -> EdgeBudget<'a> {
        EdgeBudget {
            project,
            pointers: self,
            remaining: limit,
        }
    }
}

pub struct EdgeBudget<'a> {
    project: &'a str,
    pointers: &'a TicketPointers,
    remaining: i64,
}

impl EdgeBudget<'_> {
    /// A SQL limit is safe only when every returned row will be charged.
    pub fn indexed_limit(&self) -> Option<i64> {
        self.pointers.files.is_empty().then_some(self.remaining + 1)
    }

    pub fn charge(&mut self, project: Option<&str>, source: &str, count: usize) -> Option<()> {
        if project == Some(self.project) && self.pointers.files.contains(source) {
            return Some(());
        }
        self.charge_work(count)
    }

    pub fn charge_work(&mut self, count: usize) -> Option<()> {
        let left = self.remaining.checked_sub(i64::try_from(count).ok()?)?;
        if left < 0 {
            return None;
        }
        self.remaining = left;
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_and_work_edges_keep_their_limit_even_with_a_matching_local_file() {
        let mut pointers = TicketPointers::default();
        assert_eq!(pointers.budget("p", 2).indexed_limit(), Some(3));
        pointers.insert("file".into(), true, false);
        let mut budget = pointers.budget("p", 2);
        budget.charge(Some("p"), "work", 2).unwrap();
        budget.charge(Some("p"), "file", 160_001).unwrap();
        assert!(budget.charge(Some("other"), "file", 1).is_none());
        assert!(budget.charge_work(1).is_none());
        assert!(!pointers.ignored.contains("file"));
    }
}
