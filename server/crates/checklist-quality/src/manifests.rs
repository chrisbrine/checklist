mod crate_map;
mod gates;
mod swift_targets;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate_map::CrateMap;
use serde::Deserialize;

use crate::tree::{Tree, parent};
use crate::{Finding, Result};

#[derive(Deserialize)]
pub(crate) struct Metadata {
    pub(crate) target_directory: PathBuf,
    workspace_root: PathBuf,
    packages: Vec<Package>,
    pub(crate) workspace_members: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    id: String,
    version: String,
    manifest_path: String,
    dependencies: Vec<Dependency>,
    targets: Vec<Target>,
    features: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    rename: Option<String>,
    kind: Option<String>,
    path: Option<String>,
    features: Vec<String>,
}

#[derive(Deserialize)]
struct Target {
    name: String,
    src_path: String,
    kind: Vec<String>,
    test: bool,
}

pub(crate) fn findings(root: &Path, tree: &mut Tree, metadata: &Metadata) -> Result<Vec<Finding>> {
    let map = CrateMap::load(root)?;
    let by_path = member_paths(metadata);
    let mut findings = Vec::new();
    let mut all_production = BTreeSet::new();
    let mut all_tests = BTreeSet::new();
    let mut packages = Vec::new();
    for package in metadata.members() {
        let paths = PackagePaths::resolve(root, package, tree)?;
        all_production.extend(paths.production.iter().cloned());
        all_tests.extend(paths.testing.iter().cloned());
        packages.push((package, paths));
    }
    let templates = gates::cases(root, tree)?;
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
    findings.extend(swift_targets::findings(root, tree)?);
    Ok(findings)
}

pub(crate) fn metadata(
    workspace: &Path,
    toolchain: Option<&crate::compiler::Toolchain>,
) -> Result<Metadata> {
    let mut command = Command::new("cargo");
    if let Some(toolchain) = toolchain {
        toolchain.configure(&mut command);
    }
    let output = command
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .current_dir(workspace)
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

#[derive(Deserialize)]
struct Lockfile {
    package: Vec<LockedPackage>,
}

#[derive(Deserialize)]
struct LockedPackage {
    name: String,
    version: String,
    source: Option<String>,
}

impl Metadata {
    pub(crate) fn require_workspace_path_packages(&self) -> Result<()> {
        let path = self.workspace_root.join("Cargo.lock");
        let contents = fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let lock: Lockfile = toml::from_str(&contents)
            .map_err(|error| format!("cannot parse {}: {error}", path.display()))?;
        // Cargo cannot lock two path packages with the same name and version.
        let members: BTreeSet<_> = self.members().map(|p| (&p.name, &p.version)).collect();
        for package in lock.package {
            if package.source.is_none() && !members.contains(&(&package.name, &package.version)) {
                return Err(format!(
                    "path package {} {} is not a workspace member (in {})",
                    package.name,
                    package.version,
                    path.display()
                )
                .into());
            }
        }
        Ok(())
    }

    pub(crate) fn member_directories(&self) -> BTreeSet<&str> {
        self.members()
            .map(|package| parent(&package.manifest_path))
            .collect()
    }

    fn members(&self) -> impl Iterator<Item = &Package> {
        self.packages
            .iter()
            .filter(|package| self.workspace_members.contains(&package.id))
    }
}

fn member_paths(metadata: &Metadata) -> BTreeMap<&str, &str> {
    metadata
        .members()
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
    let mut findings = fixture_feature_findings(package);
    if !map.owns(&package.name) {
        findings.push(Finding::new("unmapped-crate", &package.name, 1, 0));
    }
    for dep in &package.dependencies {
        if let Some(peer) = dep.path.as_deref().and_then(|path| by_path.get(path))
            && !map.permits(&package.name, peer, dep.kind.as_deref())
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

pub(crate) fn is_fixture_feature(feature: &str) -> bool {
    matches!(feature, "difftest-fixture" | "media-intake-test-support")
}

fn fixture_feature_findings(package: &Package) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (feature, entries) in &package.features {
        if is_fixture_feature(feature) {
            continue;
        }
        for entry in entries {
            let selected = entry
                .split_once('/')
                .map_or(entry.as_str(), |(_, name)| name);
            if is_fixture_feature(selected) {
                findings.push(fixture_feature_finding(
                    package,
                    format!("feature/{feature}/{entry}"),
                ));
            }
        }
    }
    findings.extend(
        package
            .dependencies
            .iter()
            .flat_map(|dep| fixture_dependency_findings(package, dep)),
    );
    findings
}

fn fixture_dependency_findings<'a>(
    package: &'a Package,
    dependency: &'a Dependency,
) -> impl Iterator<Item = Finding> + 'a {
    let kind = dependency.kind.as_deref().unwrap_or("normal");
    let name = dependency.rename.as_ref().unwrap_or(&dependency.name);
    dependency
        .features
        .iter()
        .filter(move |feature| kind != "dev" && is_fixture_feature(feature))
        .map(move |feature| fixture_feature_finding(package, format!("{kind}/{name}/{feature}")))
}

fn fixture_feature_finding(package: &Package, activation: String) -> Finding {
    Finding::new(
        "rust-production-fixture-feature",
        format!("{}::{activation}", package.name),
        1,
        0,
    )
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
    use super::{
        CrateMap, Dependency, Package, PackagePaths, dependency_findings, fixture_feature_findings,
    };
    use crate::tree::{Source, Tree};
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn rejects_fixture_feature_activation_by_production_edges() {
        let package = serde_json::from_value(serde_json::json!({
            "name": "a",
            "id": "a",
            "version": "0.0.0",
            "manifest_path": "a/Cargo.toml",
            "dependencies": [
                {"name": "owner", "rename": "alias", "features": ["difftest-fixture"]},
                {"name": "builder", "kind": "build", "features": ["media-intake-test-support"]},
                {"name": "owner", "kind": "dev", "features": ["difftest-fixture"]},
                {"name": "support", "features": ["other-fixture", "difftest-fixture-extra"]}
            ],
            "targets": [],
            "features": {
                "default": ["difftest-fixture", "production"],
                "difftest-fixture": ["alias/difftest-fixture"],
                "media-intake-test-support": ["alias/media-intake-test-support"],
                "production": ["alias?/media-intake-test-support", "alias/difftest-fixture-extra"]
            }
        }))
        .unwrap();
        let subjects: Vec<_> = fixture_feature_findings(&package)
            .into_iter()
            .map(|finding| finding.subject)
            .collect();
        assert_eq!(
            subjects,
            [
                "a::feature/default/difftest-fixture",
                "a::feature/production/alias?/media-intake-test-support",
                "a::normal/alias/difftest-fixture",
                "a::build/builder/media-intake-test-support",
            ]
        );
    }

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
            features: vec![],
        };
        let mut package = Package {
            name: "a".into(),
            id: "a".into(),
            version: "0.0.0".into(),
            manifest_path: "a/Cargo.toml".into(),
            dependencies: vec![dep("used-peer"), dep("unused")],
            targets: vec![],
            features: BTreeMap::new(),
        };
        let paths = PackagePaths {
            production: BTreeSet::from([path.into()]),
            ..PackagePaths::default()
        };
        let peers = BTreeMap::from([("used-peer", "used-peer"), ("unused", "unused")]);
        let map: CrateMap =
            toml::from_str("[crates.a]\narea = 'A'\ndependencies = ['used-peer']").unwrap();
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
