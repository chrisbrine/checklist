use std::collections::BTreeSet;
use std::path::Path;

use super::{Dependency, Package, Target, over};
use crate::tree::{Tree, join, parent};
use crate::{Finding, Result};

#[derive(Default)]
pub(super) struct PackagePaths {
    pub(super) production: BTreeSet<String>,
    pub(super) testing: BTreeSet<String>,
    pub(super) build: BTreeSet<String>,
    pub(super) test_sources: Vec<(String, BTreeSet<String>)>,
    pub(super) local_dependencies: Vec<Dependency>,
}

impl PackagePaths {
    pub(super) fn resolve(root: &Path, package: &Package, tree: &Tree) -> Result<Self> {
        let mut paths = Self::default();
        for target in &package.targets {
            let entry = target_entry(root, tree, target)?;
            paths.add_target(tree, target, &entry);
        }
        Ok(paths)
    }

    fn add_target(&mut self, tree: &Tree, target: &Target, entry: &str) {
        let kind = target.kind.first().map_or("", String::as_str);
        let normal = tree.reachable(entry, false);
        match kind {
            "custom-build" => {
                self.build.extend(normal.iter().cloned());
                self.production.extend(normal);
            }
            "example" | "bench" => self.testing.extend(tree.reachable(entry, true)),
            "test" => self.add_tests(tree, &target.name, entry, "integration"),
            _ if target.test => {
                self.production.extend(normal);
                self.add_tests(tree, &target.name, entry, kind);
            }
            _ => self.production.extend(normal),
        }
    }

    pub(super) fn add_tests(&mut self, tree: &Tree, target: &str, entry: &str, kind: &str) {
        let testing = tree.reachable(entry, true);
        self.testing.extend(testing.iter().cloned());
        self.test_sources
            .push((format!("{kind}/{target}"), testing));
    }

    pub(super) fn findings(&self, package: &str, tree: &Tree) -> Vec<Finding> {
        let source_lines = self
            .production
            .iter()
            .map(|file| tree.files[file].lines_for(false))
            .sum();
        let mut findings = over("rust-crate-lines", package, source_lines, 5_000)
            .into_iter()
            .collect::<Vec<_>>();
        findings.extend(self.test_sources.iter().filter_map(|(name, files)| {
            let lines = files
                .iter()
                .map(|file| tree.files[file].lines_for(true))
                .sum();
            over(
                "rust-test-target-lines",
                format!("{package}::{name}"),
                lines,
                5_000,
            )
        }));
        findings
    }
}

fn target_entry(root: &Path, tree: &Tree, target: &Target) -> Result<String> {
    let path = Path::new(&target.src_path);
    let relative = path
        .strip_prefix(root)?
        .to_str()
        .ok_or("non-UTF-8 target path")?;
    let entry = join("", relative);
    if !tree.files.contains_key(&entry) || (relative != entry && !same_target(root, path, &entry)?)
    {
        return Err(format!("missing source for Cargo target {}: {entry}", target.name).into());
    }
    Ok(entry)
}

fn same_target(root: &Path, path: &Path, entry: &str) -> Result<bool> {
    let directory = path.parent().ok_or("Cargo target has no parent")?;
    Ok(path.canonicalize()? == root.join(entry)
        && directory.canonicalize()? == root.join(parent(entry)))
}
