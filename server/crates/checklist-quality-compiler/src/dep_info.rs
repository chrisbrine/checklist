use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::events::{Artifact, Event, Target};
use crate::Result;

pub(super) fn verify(output: &[u8], workspace: &Path, members: &BTreeSet<String>) -> Result<()> {
    let root = workspace
        .parent()
        .ok_or("workspace has no repository root")?;
    let mut artifacts = Vec::new();
    let mut generated = HashMap::<String, Vec<PathBuf>>::new();
    for line in std::str::from_utf8(output)?.lines() {
        match serde_json::from_str(line)? {
            Event::CompilerArtifact(artifact) => artifacts.push(artifact),
            Event::BuildScriptExecuted {
                package_id,
                out_dir,
            } => {
                generated.entry(package_id).or_default().push(out_dir);
            }
            _ => {}
        }
    }
    if artifacts.is_empty() {
        return Err("Cargo reported no artifacts for the dep-info audit".into());
    }
    let repository = Repository {
        identity: FileIdentity::of(&fs::metadata(root)?),
        workspace,
        registry: std::env::var_os("CARGO_HOME")
            .and_then(|home| workspace.join(home).canonicalize().ok())
            .map(|home| home.join("registry/src")),
    };
    let mut canonical = HashMap::new();
    for unit in artifacts {
        let out_dirs = generated
            .get(&unit.package_id)
            .map_or(&[][..], Vec::as_slice);
        let audited = members.contains(&unit.package_id);
        let build = if unit.fresh { "fresh" } else { "rebuilt" };
        check_unit(&unit, &repository, audited, out_dirs, &mut canonical).map_err(|error| {
            format!(
                "dep-info for {}, {build} unit {} ({:?}, {}): {error}",
                unit.package_id,
                unit.target.name,
                unit.target.kind,
                unit.target.src_path.display()
            )
        })?;
    }
    Ok(())
}

struct Repository<'a> {
    identity: FileIdentity,
    workspace: &'a Path,
    registry: Option<PathBuf>,
}

fn check_unit(
    unit: &Artifact,
    repository: &Repository<'_>,
    audited: bool,
    out_dirs: &[PathBuf],
    canonical: &mut HashMap<PathBuf, PathBuf>,
) -> Result<()> {
    let path = unit_dep_info(&unit.target, &unit.filenames)?;
    let text = fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let sources = dependencies(&path, &text)?;
    if !audited {
        let package = unit
            .manifest_path
            .parent()
            .ok_or("manifest has no package directory")?;
        let scope = SourceScope {
            repository: repository.identity,
            workspace: repository.workspace,
            package,
            external_dirs: external_dirs(unit, repository.registry.as_deref(), out_dirs)?,
        };
        scope
            .verify(&sources, &unit.target.src_path, canonical)
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

impl FileIdentity {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

fn external_dirs(
    unit: &Artifact,
    registry: Option<&Path>,
    out_dirs: &[PathBuf],
) -> Result<Vec<FileIdentity>> {
    let mut directories = Vec::new();
    if let Some(package) = registry.and_then(|registry| registry_package(unit, registry)) {
        directories.push(FileIdentity::of(&fs::metadata(package)?));
    }
    for out in out_dirs {
        // Exempt this package's Cargo output, without following a symlink at the output root.
        let metadata = fs::symlink_metadata(out)?;
        if metadata.is_dir() {
            directories.push(FileIdentity::of(&metadata));
        }
    }
    Ok(directories)
}

fn registry_package<'a>(unit: &'a Artifact, registry: &Path) -> Option<&'a Path> {
    // A staged checkout can share its root with an independent Cargo cache. Only the exact
    // registry package directory is external. A path override gets a path package identity.
    let (_, spec) = unit
        .package_id
        .strip_prefix("registry+")?
        .rsplit_once('#')?;
    let (name, version) = spec.rsplit_once('@')?;
    let package = unit.manifest_path.parent()?;
    let mut relative = package.strip_prefix(registry).ok()?.components();
    relative.next()?; // Cargo's registry index directory.
    if relative.as_path() != Path::new(&format!("{name}-{version}")) {
        return None;
    }
    (package.canonicalize().ok()?.as_path() == package).then_some(package)
}

fn unit_dep_info(target: &Target, filenames: &[PathBuf]) -> Result<PathBuf> {
    let crate_name = target.name.replace('-', "_");
    let paths: BTreeSet<_> = filenames
        .iter()
        .filter_map(|artifact| dep_info_path(artifact, &crate_name, target.is_build_script()))
        .collect();
    if paths.len() != 1 {
        return Err(format!("cannot identify one rustc dep-info file for {filenames:?}").into());
    }
    paths
        .into_iter()
        .next()
        .ok_or_else(|| "missing dep-info filename".into())
}

fn dep_info_path(artifact: &Path, crate_name: &str, build_script: bool) -> Option<PathBuf> {
    let directory = artifact.parent()?;
    // Cargo publishes the build script executable under an alias inside its hashed directory.
    let output = if build_script { directory } else { artifact };
    let (stem, suffix) = output
        .file_name()?
        .to_str()?
        .split('.')
        .next()?
        .rsplit_once('-')?;
    if suffix.len() != 16 || !suffix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    if !build_script && stem != crate_name && stem.strip_prefix("lib") != Some(crate_name) {
        return None;
    }
    Some(directory.join(format!("{crate_name}-{suffix}.d")))
}

fn dependencies(path: &Path, text: &str) -> Result<Vec<String>> {
    let output = path
        .to_str()
        .ok_or("non-UTF-8 dep-info path")?
        .replace(' ', "\\ ");
    // rustc writes its dep-info target first, with a space-escaped list on one line.
    let inputs = text
        .lines()
        .next()
        .and_then(|line| line.strip_prefix(&output)?.strip_prefix(": "))
        .filter(|inputs| !inputs.is_empty())
        .ok_or_else(|| format!("{}: missing rustc dependency rule", path.display()))?;
    let paths: Vec<_> = text
        .lines()
        .skip(2)
        .filter(|line| !line.starts_with("# env-dep:"))
        .filter_map(|line| line.strip_suffix(':'))
        .collect();
    // The phony rules delimit paths even when they contain escaped spaces. Cross-check the
    // complete list against the first rule to reject truncated or ambiguous dependency lists.
    if paths.join(" ") != inputs || paths.contains(&"") {
        return Err(format!("{}: malformed rustc dependency rule", path.display()).into());
    }
    Ok(paths
        .into_iter()
        .map(|path| path.replace("\\ ", " "))
        .collect())
}

struct SourceScope<'a> {
    repository: FileIdentity,
    workspace: &'a Path,
    package: &'a Path,
    external_dirs: Vec<FileIdentity>,
}

impl SourceScope<'_> {
    fn verify(
        &self,
        sources: &[String],
        entry: &Path,
        canonical: &mut HashMap<PathBuf, PathBuf>,
    ) -> Result<()> {
        let bases = self.source_bases(Path::new(&sources[0]), entry);
        for source in sources {
            self.verify_source(Path::new(source), &bases, canonical)?;
        }
        Ok(())
    }

    fn verify_source(
        &self,
        source: &Path,
        bases: &[&Path],
        canonical: &mut HashMap<PathBuf, PathBuf>,
    ) -> Result<()> {
        verify_scoped_source(self, source, bases, canonical)
    }

    fn source_bases(&self, first: &Path, entry: &Path) -> Vec<&Path> {
        resolve_source_bases(self, first, entry)
    }

    fn check_path(&self, path: &Path) -> Result<()> {
        check_scoped_path(self, path)
    }
}

fn verify_scoped_source(
    scope: &SourceScope<'_>,
    source: &Path,
    bases: &[&Path],
    canonical: &mut HashMap<PathBuf, PathBuf>,
) -> Result<()> {
    let mut resolved = false;
    for base in bases {
        let Some(path) = canonical_path(canonical, base.join(source)) else {
            continue;
        };
        resolved = true;
        scope.check_path(path)?;
        if source.is_absolute() {
            return Ok(());
        }
    }
    if !resolved {
        return Err(format!("cannot resolve rustc dependency {}", source.display()).into());
    }
    Ok(())
}

fn resolve_source_bases<'a>(scope: &SourceScope<'a>, first: &Path, entry: &Path) -> Vec<&'a Path> {
    let candidates = [scope.workspace, scope.package];
    // Local units commonly use workspace-relative paths. Anchor them to Cargo's entry point
    // when it agrees. Otherwise check both known bases and refuse unresolvable paths.
    if first.is_relative()
        && let Ok(entry) = entry.canonicalize()
    {
        let matching: Vec<_> = candidates
            .into_iter()
            .filter(|base| {
                base.join(first)
                    .canonicalize()
                    .as_ref()
                    .is_ok_and(|path| path == &entry)
            })
            .collect();
        if !matching.is_empty() {
            return matching;
        }
    }
    candidates.to_vec()
}

fn check_scoped_path(scope: &SourceScope<'_>, path: &Path) -> Result<()> {
    for ancestor in path.ancestors().skip(1) {
        let directory = FileIdentity::of(&fs::metadata(ancestor)?);
        if directory == scope.repository {
            return Err(format!("unaudited unit reads repository file {}", path.display()).into());
        }
        if scope.external_dirs.contains(&directory) {
            return Ok(());
        }
    }
    Ok(())
}

fn canonical_path(cache: &mut HashMap<PathBuf, PathBuf>, path: PathBuf) -> Option<&Path> {
    match cache.entry(path) {
        std::collections::hash_map::Entry::Occupied(found) => Some(found.into_mut()),
        std::collections::hash_map::Entry::Vacant(slot) => {
            let canonical = slot.key().canonicalize().ok()?;
            Some(slot.insert(canonical))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_distinct_hashed_artifacts_and_build_scripts() {
        for (artifact, target, build_script, expected) in [
            (
                "/target/debug/deps/libtool-0123456789abcdef.rmeta",
                "tool",
                false,
                "/target/debug/deps/tool-0123456789abcdef.d",
            ),
            (
                "/target/wasm32/debug/deps/tool-abcdef0123456789.wasm",
                "tool",
                false,
                "/target/wasm32/debug/deps/tool-abcdef0123456789.d",
            ),
            (
                "/target/debug/build/tool-abcdef0123456789/build-script-build",
                "build_script_build",
                true,
                "/target/debug/build/tool-abcdef0123456789/build_script_build-abcdef0123456789.d",
            ),
        ] {
            assert_eq!(
                dep_info_path(Path::new(artifact), target, build_script),
                Some(PathBuf::from(expected))
            );
        }
    }

    #[test]
    fn reads_escaped_dependencies_and_refuses_missing_or_malformed_rules() {
        let path = Path::new("/target dir/example.d");
        let rule = concat!(
            "/target\\ dir/example.d: source.rs src/space\\ name.rs /other/file.txt\n\n",
            "source.rs:\nsrc/space\\ name.rs:\n/other/file.txt:\n"
        );
        assert_eq!(
            dependencies(path, rule).unwrap(),
            ["source.rs", "src/space name.rs", "/other/file.txt"]
        );
        for text in ["", "another.d: source.rs\n\n", rule.lines().next().unwrap()] {
            assert!(dependencies(path, text).is_err());
        }
    }

    #[test]
    fn repository_membership_uses_resolved_directory_identity() {
        let executable = std::env::current_exe().unwrap();
        let fixture = executable
            .parent()
            .unwrap()
            .join(format!("quality-dep-info-{}", std::process::id()));
        let root = fixture.join("Repository");
        let support = root.join("support");
        fs::create_dir_all(&support).unwrap();
        for name in ["Cap.RS", "included.txt", "README"] {
            fs::write(support.join(name), "fixture").unwrap();
        }
        let alias = fixture.join("alias");
        std::os::unix::fs::symlink(&support, &alias).unwrap();
        let external = fixture.join("outside.txt");
        fs::write(&external, "fixture").unwrap();
        let scope = SourceScope {
            repository: FileIdentity::of(&fs::metadata(&root).unwrap()),
            workspace: &support,
            package: &fixture,
            external_dirs: Vec::new(),
        };
        let mut paths = HashMap::new();
        for source in [
            alias.join("Cap.RS"),
            support.join("../support/included.txt"),
            PathBuf::from("support/README"),
        ] {
            let error = scope
                .verify_source(&source, &[&root], &mut paths)
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("unaudited unit reads repository file")
            );
        }
        scope
            .verify_source(&external, &[&root], &mut paths)
            .unwrap();
    }

    #[test]
    fn a_fresh_member_with_missing_dep_info_fails_with_unit_and_file() {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"));
        let artifact = workspace.join("deps/libexample-0123456789abcdef.rmeta");
        let event = serde_json::json!({
            "reason": "compiler-artifact",
            "package_id": "test-package",
            "manifest_path": workspace.join("Cargo.toml"),
            "target": {"name": "example", "kind": ["lib"], "edition": "2024", "src_path": "src/lib.rs"},
            "filenames": [artifact],
            "fresh": true,
        });
        let error = verify(
            event.to_string().as_bytes(),
            workspace,
            &BTreeSet::from(["test-package".into()]),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("test-package, fresh unit example"),
            "{error}"
        );
        assert!(error.contains("deps/example-0123456789abcdef.d"), "{error}");
    }
}
