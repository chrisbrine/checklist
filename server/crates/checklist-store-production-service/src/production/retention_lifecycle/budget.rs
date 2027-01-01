pub enum KeyBudget {
    Required(usize),
    Lookahead(usize),
}

impl KeyBudget {
    pub(super) fn fits(&self, first: bool, total: usize) -> bool {
        match *self {
            // A large required ticket can progress on its own. Lookahead
            // joins an existing batch, even on its first candidate.
            Self::Required(limit) => first || total <= limit,
            Self::Lookahead(remaining) => total <= remaining,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::KeyBudget;

    #[test]
    fn only_the_first_required_ticket_can_exceed_the_key_budget() {
        let extra = KeyBudget::Lookahead(4_000);
        assert!(extra.fits(true, 4_000));
        assert!(!extra.fits(true, 4_001));
        assert!(!extra.fits(false, 4_001));
        assert!(!extra.fits(true, 7_000));
        let required = KeyBudget::Required(8_000);
        assert!(required.fits(true, 8_001));
        assert!(required.fits(false, 8_000));
        assert!(!required.fits(false, 8_001));
    }
}
