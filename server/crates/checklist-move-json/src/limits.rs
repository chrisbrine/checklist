//! Byte and numeric bounds shared by the importer and the private verifier.

use std::{collections::BTreeMap, sync::LazyLock};

static LIMITS: LazyLock<BTreeMap<&str, usize>> = LazyLock::new(|| {
    include_str!("limits.txt")
        .lines()
        .map(|line| {
            let (key, value) = line.split_once(' ').expect("move limit key and value");
            (key, value.parse().expect("move limit integer"))
        })
        .collect()
});

pub fn get(name: &str) -> usize {
    LIMITS[name]
}
