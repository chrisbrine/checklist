mod gates;
mod swift_targets;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use serde::Deserialize;

use crate::tree::{Tree, parent};
use crate::{Finding, Result};

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_members: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    id: String,
    manifest_path: String,
    dependencies: Vec<Dependency>,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    rename: Option<String>,
    kind: Option<String>,
    path: Option<String>,
}

#[derive(Deserialize)]
struct Target {
    name: String,
    src_path: String,
    kind: Vec<String>,
    test: bool,
}

#[derive(Deserialize)]
struct CrateMap {
    crates: BTreeMap<String, BTreeSet<String>>,
}

pub(crate) fn findings(root: &Path, tree: &mut Tree) -> Result<Vec<Finding>> {
    let root = root.canonicalize()?;
    let metadata = metadata(&root)?;
    let map = fs::read_to_string(root.join("quality/crates.toml"))?;
    let map: CrateMap = toml::from_str(&map)?;
    let by_path = member_paths(&metadata);
    let mut findings = Vec::new();
    let mut all_production = BTreeSet::new();
    let mut all_tests = BTreeSet::new();
    let members = metadata
        .packages
        .iter()
        .filter(|p| metadata.workspace_members.contains(&p.id));
    let mut packages = Vec::new();
    for package in members {
        let paths = PackagePaths::resolve(&root, package, tree)?;
        all_production.extend(paths.production.iter().cloned());
        all_tests.extend(paths.testing.iter().cloned());
        packages.push((package, paths));
    }
    let templates = gates::cases(&root, tree)?;
    for (_, paths) in &templates {
        all_tests.extend(paths.testing.iter().cloned());
    }
    for (path, file) in &mut tree.files {
        file.owned = all_tests.contains(path) || all_production.contains(path);
        if file.owned {
            file.test_only = !all_production.contains(path);
        }
    }
    for (package, paths) in packages {
        findings.extend(dependency_findings(package, &by_path, &map, &paths, tree));
        findings.extend(paths.findings(&package.name, tree));
    }
    for (name, paths) in templates {
        findings.extend(gates::unused(&name, &paths, tree));
        findings.extend(paths.findings(&name, tree));
    }
    findings.extend(swift_targets::findings(&root, tree)?);
    Ok(findings)
}

fn metadata(root: &Path) -> Result<Metadata> {
    let output = Command::new("cargo")
        .args([
            "metadata",
            "--offline",
            "--locked",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .current_dir(root.join("server"))
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "server Cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn member_paths(metadata: &Metadata) -> BTreeMap<&str, &str> {
    metadata
        .packages
        .iter()
        .filter(|package| metadata.workspace_members.contains(&package.id))
        .map(|package| (parent(&package.manifest_path), package.name.as_str()))
        .collect()
}

#[derive(Default)]
struct PackagePaths {
    production: BTreeSet<String>,
    testing: BTreeSet<String>,
    build: BTreeSet<String>,
    test_sources: Vec<(String, BTreeSet<String>)>,
    local_dependencies: Vec<Dependency>,
}

impl PackagePaths {
    fn resolve(root: &Path, package: &Package, tree: &Tree) -> Result<Self> {
        let mut paths = Self::default();
        for target in &package.targets {
            let entry = Path::new(&target.src_path)
                .strip_prefix(root)?
                .to_str()
                .ok_or("non-UTF-8 target path")?;
            if !tree.files.contains_key(entry) {
                return Err(
                    format!("missing source for Cargo target {}: {entry}", target.name).into(),
                );
            }
            paths.add_target(tree, target, entry);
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
            _ => {
                self.production.extend(normal);
                if target.test {
                    self.add_tests(tree, &target.name, entry, kind);
                }
            }
        }
    }

    fn add_tests(&mut self, tree: &Tree, target: &str, entry: &str, kind: &str) {
        let testing = tree.reachable(entry, true);
        self.testing.extend(testing.iter().cloned());
        self.test_sources
            .push((format!("{kind}/{target}"), testing));
    }

    fn findings(&self, package: &str, tree: &Tree) -> Vec<Finding> {
        let source_lines = self
            .production
            .iter()
            .map(|file| tree.files[file].lines_for(false))
            .sum();
        let mut findings = over("rust-crate-lines", package, source_lines, 10_000)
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

fn dependency_findings(
    package: &Package,
    by_path: &BTreeMap<&str, &str>,
    map: &CrateMap,
    paths: &PackagePaths,
    tree: &Tree,
) -> Vec<Finding> {
    let normal_ids = identifiers(tree, paths.production.iter().chain(&paths.testing));
    let dev_ids = identifiers(tree, &paths.testing);
    let build_ids = identifiers(tree, &paths.build);
    let mut findings = Vec::new();
    let allowed = map.crates.get(&package.name);
    if allowed.is_none() {
        findings.push(Finding::new("unmapped-crate", &package.name, 1, 0));
    }
    for dep in &package.dependencies {
        if let Some(peer) = dep.path.as_deref().and_then(|path| by_path.get(path))
            && !allowed.is_some_and(|allowed| allowed.contains(*peer))
        {
            findings.push(Finding::new(
                "unlisted-workspace-dependency",
                format!("{}::{peer}", package.name),
                1,
                0,
            ));
        }
        let ids = match dep.kind.as_deref() {
            Some("dev") => &dev_ids,
            Some("build") => &build_ids,
            _ => &normal_ids,
        };
        findings.extend(unused_dependency(&package.name, dep, ids));
    }
    findings
}

fn unused_dependency(package: &str, dep: &Dependency, ids: &HashSet<&str>) -> Option<Finding> {
    let external_name = dep.rename.as_ref().unwrap_or(&dep.name).replace('-', "_");
    if ids.contains(external_name.as_str()) {
        return None;
    }
    let kind = dep.kind.as_deref().unwrap_or("normal");
    Some(Finding::new(
        "unused-dependency",
        format!("{package}::{kind}/{external_name}"),
        1,
        0,
    ))
}

fn identifiers<'a>(
    tree: &'a Tree,
    files: impl IntoIterator<Item = &'a String>,
) -> HashSet<&'a str> {
    files
        .into_iter()
        .flat_map(|path| {
            tree.files[path]
                .code
                .code
                .split(|c: char| !c.is_alphanumeric() && c != '_')
        })
        .filter(|token| !token.is_empty())
        .collect()
}

fn over(rule: &str, name: impl Into<String>, count: usize, limit: usize) -> Option<Finding> {
    (count > limit).then(|| Finding::new(rule, name, count, limit))
}

#[cfg(test)]
mod tests {
    use super::{CrateMap, Dependency, Package, PackagePaths, dependency_findings};
    use crate::tree::{Source, Tree};
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn rejects_unlisted_dependencies_and_ignores_names_in_strings_or_comments() {
        let path = "server/crates/a/src/lib.rs";
        let input = "use used_peer::Thing; const LABEL: &str = \"unused\"; // unused";
        let tree = Tree {
            files: BTreeMap::from([(path.into(), Source::parse(path, input).unwrap())]),
        };
        let dep = |name: &str| Dependency {
            name: name.into(),
            rename: None,
            kind: None,
            path: Some(name.into()),
        };
        let mut package = Package {
            name: "a".into(),
            id: "a".into(),
            manifest_path: "a/Cargo.toml".into(),
            dependencies: vec![dep("used-peer"), dep("unused")],
            targets: vec![],
        };
        let paths = PackagePaths {
            production: BTreeSet::from([path.into()]),
            ..PackagePaths::default()
        };
        let peers = BTreeMap::from([("used-peer", "used-peer"), ("unused", "unused")]);
        let map = CrateMap {
            crates: BTreeMap::from([("a".into(), BTreeSet::from(["used-peer".into()]))]),
        };
        let findings = dependency_findings(&package, &peers, &map, &paths, &tree);
        assert_eq!(
            findings.iter().map(|f| f.rule.as_str()).collect::<Vec<_>>(),
            ["unlisted-workspace-dependency", "unused-dependency"]
        );
        package.dependencies.pop();
        assert!(dependency_findings(&package, &peers, &map, &paths, &tree).is_empty());
    }

    #[test]
    fn tests_crate_and_test_binary_caps_separately() {
        let path = "server/crates/a/src/lib.rs";
        let mut source = Source::parse(path, "").unwrap();
        source.lines = 10_001;
        let mut tree = Tree {
            files: BTreeMap::from([(path.into(), source)]),
        };
        let test_path = "server/crates/a/tests/sample.rs";
        let mut test = Source::parse(test_path, "").unwrap();
        test.lines = 5_001;
        tree.files.insert(test_path.into(), test);
        let paths = PackagePaths {
            production: BTreeSet::from([path.into()]),
            test_sources: vec![(
                "integration/sample".into(),
                BTreeSet::from([test_path.into(), path.into()]),
            )],
            ..PackagePaths::default()
        };
        assert_eq!(paths.findings("a", &tree).len(), 2);
        tree.files.get_mut(path).unwrap().lines -= 1;
        tree.files.get_mut(test_path).unwrap().lines -= 1;
        assert!(paths.findings("a", &tree).is_empty());
    }
}
