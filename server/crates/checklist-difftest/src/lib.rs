//! Support for comparing the Rust and Swift services.

pub mod invocation;

pub mod comparison {
    /// Compares operation sequences without treating reordered operations as equal.
    pub fn matches<T: PartialEq>(expected: &[T], actual: &[T]) -> bool {
        expected == actual
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn comparison_preserves_order() {
        assert!(super::comparison::matches(&["a", "b"], &["a", "b"]));
        assert!(!super::comparison::matches(&["a", "b"], &["b", "a"]));
    }
}
