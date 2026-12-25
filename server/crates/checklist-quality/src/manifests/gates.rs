use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::tree::{Tree, join};
use crate::{Finding, Result};

use super::{Dependency, PackagePaths, identifiers, unused_dependency};

#[derive(Deserialize)]
struct Manifest {
    package: Package,
    test: Vec<Test>,
    #[serde(default)]
    dependencies: std::collections::BTreeMap<String, toml::Value>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
}

#[derive(Deserialize)]
struct Test {
    name: String,
    path: String,
}

pub(super) fn cases(root: &Path, tree: &Tree) -> Result<Vec<(String, PackagePaths)>> {
    let mut manifests = Vec::new();
    discover(&root.join("server/crates"), &mut manifests)?;
    manifests.sort_unstable();
    manifests
        .into_iter()
        .map(|path| load(&path, tree))
        .collect()
}

fn discover(folder: &Path, manifests: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() && !entry.file_name().to_string_lossy().starts_with('.') {
            discover(&entry.path(), manifests)?;
        } else if kind.is_file() && entry.file_name() == "Cargo.toml.in" {
            manifests.push(entry.path());
        }
    }
    Ok(())
}

fn load(path: &Path, tree: &Tree) -> Result<(String, PackagePaths)> {
    let manifest: Manifest = toml::from_str(&fs::read_to_string(path)?)?;
    let mut paths = PackagePaths::default();
    for test in manifest.test {
        let source = staged_path(&test.path);
        if !tree.files.contains_key(&source) {
            return Err(format!(
                "missing test {} from {}: {source}",
                test.name,
                path.display()
            )
            .into());
        }
        paths.add_tests(tree, &test.name, &source, "generated");
    }
    paths.local_dependencies = manifest
        .dependencies
        .into_iter()
        .map(|(key, value)| {
            let package = value.get("package").and_then(toml::Value::as_str);
            let (name, rename) = package.map_or_else(
                || (key.clone(), None),
                |package| (package.into(), Some(key.clone())),
            );
            Dependency {
                name,
                rename,
                kind: None,
                path: None,
                optional: false,
                features: vec![],
            }
        })
        .collect();
    Ok((manifest.package.name, paths))
}

pub(super) fn unused(name: &str, paths: &PackagePaths, tree: &Tree) -> Vec<Finding> {
    let ids = identifiers(tree, &paths.testing);
    paths
        .local_dependencies
        .iter()
        .filter_map(|dep| unused_dependency(name, dep, &ids))
        .collect()
}

fn staged_path(source: &str) -> String {
    join("server/target/generated-workspace", source)
}

#[cfg(test)]
mod tests {
    use super::staged_path;

    #[test]
    fn finds_targets_relative_to_the_generated_workspace() {
        assert_eq!(
            staged_path("../../crates/difftest/tests/gate.rs"),
            "server/crates/difftest/tests/gate.rs"
        );
    }
}
