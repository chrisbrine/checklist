use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::lexical::{self, Language, Lexed};
use crate::rust::{self, RustFile};
use crate::{Finding, Result, swift};

pub(crate) struct Tree {
    pub(crate) files: BTreeMap<String, Source>,
}

pub(crate) struct Source {
    pub(crate) text: String,
    pub(crate) code: Lexed,
    pub(crate) rust: Option<RustFile>,
    pub(crate) test_only: bool,
    pub(crate) owned: bool,
    pub(crate) lines: usize,
    language: Language,
}

impl Tree {
    pub(crate) fn read(root: &Path) -> Result<Self> {
        let mut files = BTreeMap::new();
        for target in ["server", "apps/macos"] {
            read_directory(root, target, &mut files)?;
        }
        Ok(Self { files })
    }

    pub(crate) fn findings(&self) -> Vec<Finding> {
        self.files
            .iter()
            .flat_map(|(path, file)| file.findings(path))
            .collect()
    }

    pub(crate) fn reachable(&self, root: &str, test: bool) -> BTreeSet<String> {
        reachable_paths(self, root, test)
    }
}

fn reachable_paths(tree: &Tree, root: &str, test: bool) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut next = vec![(root.to_owned(), parent(root).to_owned())];
    while let Some((path, base)) = next.pop() {
        let Some(file) = tree
            .files
            .get(&path)
            .and_then(|source| source.rust.as_ref())
        else {
            continue;
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        for link in file.modules.iter().filter(|link| test || !link.test_only) {
            let inline = link.directory.join("/");
            let module_dir = join(&base, &inline);
            let candidates = module_paths(link, parent(&path), &module_dir);
            next.extend(
                candidates
                    .into_iter()
                    .filter(|(path, _)| tree.files.contains_key(path)),
            );
        }
    }
    seen
}

impl Source {
    pub(crate) fn parse(path: &str, text: &str) -> Result<Self> {
        let language = language(path).ok_or_else(|| format!("unrecognized source {path}"))?;
        let rust = (language == Language::Rust)
            .then(|| rust::analyze(path, text))
            .transpose()?;
        let test_only = path
            .split('/')
            .any(|part| matches!(part, "Tests" | "tests"))
            || path.ends_with("/tests.rs");
        Ok(Self {
            text: text.to_owned(),
            code: lexical::scan(text, language),
            rust,
            test_only,
            owned: true,
            language,
            lines: text.lines().count(),
        })
    }

    pub(crate) fn lines_for(&self, test: bool) -> usize {
        if self.test_only {
            return usize::from(test) * self.lines;
        }
        let Some(rust) = &self.rust else {
            return usize::from(!test) * self.lines;
        };
        let tests: BTreeSet<_> = rust
            .test_lines
            .iter()
            .flat_map(|range| range.clone())
            .collect();
        if test {
            tests.len()
        } else {
            self.lines.saturating_sub(tests.len())
        }
    }

    fn findings(&self, path: &str) -> Vec<Finding> {
        let mut findings = lexical::commented_findings(path, &self.code, self.language);
        if let Some(finding) = file_limit(path, self) {
            findings.push(finding);
        }
        if self.language == Language::Swift {
            findings.extend(swift::findings(path, &self.code.code));
        }
        findings
    }
}

fn file_limit(path: &str, file: &Source) -> Option<Finding> {
    let (rule, limit) = match file.language {
        Language::Sql if path.split('/').any(|part| part == "migrations") => {
            ("migration-lines", 400)
        }
        Language::Sql => return None,
        _ if file.test_only => ("test-file-lines", 700),
        Language::Swift => ("source-file-lines", 400),
        Language::Rust => ("source-file-lines", 500),
    };
    (file.lines > limit).then(|| Finding::new(rule, path, file.lines, limit))
}

fn read_directory(root: &Path, local: &str, files: &mut BTreeMap<String, Source>) -> Result<()> {
    for entry in fs::read_dir(root.join(local))? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|name| format!("non-UTF-8 file name: {name:?}"))?;
        let kind = entry.file_type()?;
        let path = format!("{local}/{name}");
        if kind.is_dir() && !name.starts_with('.') && name != "target" {
            read_directory(root, &path, files)?;
        }
        if kind.is_file() && language(&path).is_some() {
            let text =
                fs::read_to_string(entry.path()).map_err(|err| format!("read {path}: {err}"))?;
            let file = Source::parse(&path, &text)?;
            files.insert(path, file);
        }
    }
    Ok(())
}

fn language(path: &str) -> Option<Language> {
    match path.rsplit_once('.')?.1 {
        "rs" => Some(Language::Rust),
        "swift" => Some(Language::Swift),
        "sql" => Some(Language::Sql),
        _ => None,
    }
}

fn module_paths(
    link: &rust::ModuleLink,
    file_dir: &str,
    module_dir: &str,
) -> Vec<(String, String)> {
    if let Some(explicit) = &link.explicit {
        let base = if link.directory.is_empty() || link.include {
            file_dir
        } else {
            module_dir
        };
        let path = join(base, explicit);
        let child_base = if link.include {
            module_dir.into()
        } else {
            parent(&path).into()
        };
        return vec![(path, child_base)];
    }
    if link.include {
        return Vec::new();
    }
    let base = join(module_dir, &link.name);
    vec![
        (format!("{base}.rs"), base.clone()),
        (format!("{base}/mod.rs"), base),
    ]
}

pub(crate) fn join(base: &str, part: &str) -> String {
    let mut components = Vec::new();
    for segment in base.split('/').chain(part.split('/')) {
        match segment {
            "" | "." => (),
            ".." => {
                components.pop();
            }
            segment => components.push(segment),
        }
    }
    components.join("/")
}

pub(crate) fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

#[cfg(test)]
mod tests {
    use super::{Source, Tree, file_limit};

    #[test]
    fn separates_source_tests_and_migrations_at_their_limits() {
        for (path, line, limit) in [
            ("server/crates/sample/src/lib.rs", "// prose\n", 500),
            ("server/crates/sample/tests/sample.rs", "// prose\n", 700),
            ("apps/macos/Sources/App/sample.swift", "// prose\n", 400),
            ("apps/macos/Tests/AppTests/sample.swift", "// prose\n", 700),
            (
                "server/crates/sample/migrations/sample.sql",
                "-- prose\n",
                400,
            ),
        ] {
            let fitting = Source::parse(path, &line.repeat(limit)).unwrap();
            assert!(file_limit(path, &fitting).is_none());
            let long = Source::parse(path, &line.repeat(limit + 1)).unwrap();
            assert_eq!(file_limit(path, &long).unwrap().value, limit + 1);
        }
    }

    #[test]
    fn resolves_explicit_and_ordinary_modules_including_test_only_links() {
        let files = [
            (
                "x/src/lib.rs",
                "mod service; #[cfg(test)] #[path = \"../support/fixtures.rs\"] mod auxiliary;",
            ),
            ("x/src/service.rs", "mod details;"),
            ("x/src/service/details.rs", ""),
            ("x/support/fixtures.rs", ""),
        ];
        let tree = Tree {
            files: files
                .into_iter()
                .map(|(path, text)| (path.into(), Source::parse(path, text).unwrap()))
                .collect(),
        };
        assert_eq!(tree.reachable("x/src/lib.rs", false).len(), 3);
        assert_eq!(tree.reachable("x/src/lib.rs", true).len(), 4);
    }
}
