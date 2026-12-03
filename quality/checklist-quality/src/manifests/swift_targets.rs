use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::lexical::{self, Language};
use crate::tree::{Tree, join};
use crate::{Finding, Result};

use super::over;

struct Target {
    name: String,
    directory: String,
    source_paths: Vec<String>,
    exclude: Vec<String>,
    test: bool,
}

pub(super) fn findings(root: &Path, tree: &mut Tree) -> Result<Vec<Finding>> {
    let path = "apps/macos/Package.swift";
    let source = fs::read_to_string(root.join(path))?;
    let targets = parse(&source)?;
    for (path, file) in &mut tree.files {
        if let Some(owner) = targets.iter().find(|target| target.contains(path)) {
            file.test_only = owner.test;
        }
    }
    Ok(targets
        .iter()
        .filter_map(|target| {
            let lines = tree
                .files
                .iter()
                .filter(|(file, _)| target.contains(file))
                .map(|(_, source)| source.lines)
                .sum();
            let (rule, cap) = if target.test {
                ("swift-test-target-lines", 5_000)
            } else {
                ("swift-module-lines", 10_000)
            };
            over(rule, &target.name, lines, cap)
        })
        .collect())
}

impl Target {
    fn from_fields(fields: &BTreeMap<&str, &str>, test: bool) -> Result<Self> {
        let name = decode(
            fields
                .get("name")
                .copied()
                .ok_or("Swift target needs a literal name")?,
        )?;
        let top = if test { "Tests" } else { "Sources" };
        let directory = fields
            .get("path")
            .map_or_else(|| Ok(format!("{top}/{name}")), |raw| decode(raw))?;
        let directory = join("apps/macos", &directory);
        let source_paths = paths(fields.get("sources").copied(), &directory)?;
        let exclude = paths(fields.get("exclude").copied(), &directory)?;
        Ok(Self {
            name,
            directory,
            source_paths,
            exclude,
            test,
        })
    }

    fn contains(&self, file: &str) -> bool {
        file.ends_with(".swift")
            && within(file, &self.directory)
            && (self.source_paths.is_empty()
                || self.source_paths.iter().any(|root| within(file, root)))
            && self.exclude.iter().all(|root| !within(file, root))
    }
}

fn within(file: &str, directory: &str) -> bool {
    file == directory
        || file
            .strip_prefix(directory)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn parse(source: &str) -> Result<Vec<Target>> {
    let scan = lexical::scan(source, Language::Swift);
    let compact: String = scan
        .normalized
        .into_iter()
        .flat_map(|(_, line)| [line, "\n".into()])
        .collect();
    let targets = target_list(&compact)?;
    list(targets).into_iter().map(parse_target).collect()
}

fn target_list(source: &str) -> Result<&str> {
    let masked = lexical::scan(source, Language::Swift).code;
    let start = masked
        .find("Package(")
        .ok_or("missing Swift Package declaration")?
        + "Package".len();
    let declaration = &source[start..];
    let end = closing(declaration, b'(', b')').ok_or("unterminated Swift Package declaration")?;
    let field = list(&declaration[1..end])
        .into_iter()
        .find_map(|part| part.strip_prefix("targets:"))
        .ok_or("missing declarative targets field in apps/macos/Package.swift")?
        .trim();
    if !field.starts_with('[') {
        return Err("Swift targets must be declared in a literal array".into());
    }
    let end = closing(field, b'[', b']').ok_or("unterminated Swift targets array")?;
    if !field[end + 1..].trim().is_empty() {
        return Err("Swift targets array cannot include a computed expression".into());
    }
    Ok(&field[1..end])
}

fn parse_target(source: &str) -> Result<Target> {
    let Some((kind, fields)) = source.split_once('(') else {
        return Err("Swift targets array requires explicit target declarations".into());
    };
    let test = match kind {
        ".testTarget" => true,
        ".target" | ".executableTarget" | ".macro" => false,
        _ => return Err(format!("unsupported Swift target declaration {kind}").into()),
    };
    let fields = fields
        .strip_suffix(')')
        .ok_or("unterminated Swift target declaration")?;
    let fields = list(fields)
        .into_iter()
        .filter_map(|part| part.split_once(':'))
        .collect();
    Target::from_fields(&fields, test)
}

fn closing(source: &str, open: u8, close: u8) -> Option<usize> {
    let mut depth = 0;
    for (offset, token) in separators(source) {
        if token == open {
            depth += 1;
        }
        if token == close {
            depth -= 1;
            if depth == 0 {
                return Some(offset);
            }
        }
    }
    None
}

fn paths(raw: Option<&str>, base: &str) -> Result<Vec<String>> {
    let Some(raw) = raw.filter(|raw| *raw != "nil") else {
        return Ok(Vec::new());
    };
    let Some(raw) = raw
        .strip_prefix('[')
        .and_then(|text| text.strip_suffix(']'))
    else {
        return Err(format!("Swift target paths must be a literal array: {raw}").into());
    };
    list(raw)
        .into_iter()
        .map(|part| decode(part).map(|part| join(base, &part)))
        .collect()
}

fn decode(raw: &str) -> Result<String> {
    serde_json::from_str(raw).map_err(|error| {
        format!("Swift target layout requires literal strings ({raw}): {error}").into()
    })
}

fn list(source: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0_i32;
    for (offset, token) in separators(source) {
        match token {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(source[start..offset].trim());
                start = offset + 1;
            }
            _ => (),
        }
    }
    parts.push(source[start..].trim());
    parts.into_iter().filter(|part| !part.is_empty()).collect()
}

fn separators(source: &str) -> Vec<(usize, u8)> {
    let blanked = lexical::scan(source, Language::Swift).code;
    blanked
        .bytes()
        .enumerate()
        .filter(|(_, byte)| b"()[]{},.".contains(byte))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{over, parse};

    #[test]
    fn rejects_computed_targets_instead_of_silently_undercounting() {
        assert!(parse(r#"Package(targets: [.target(name:"A")] + otherTargets)"#).is_err());
        assert!(parse(r#"Package(targets: [.target(name:"A"), computedTarget])"#).is_err());
    }

    #[test]
    fn respects_swift_package_paths_exclusions_and_limits() {
        let package = r#"
            Package(products: [.executable(name:"App", targets:["App"])],
                    targets: [.target(name: "App", path: "Sources/App", exclude: ["Transport"]),
            .target(name: "Transport", path: "Sources/App/Transport"),
            .testTarget(name: "FeatureTests", sources: ["Only.swift"], resources: [.copy("Data")])])
        "#;
        let targets = parse(package).unwrap();
        assert!(targets[0].contains("apps/macos/Sources/App/Watch.swift"));
        assert!(!targets[0].contains("apps/macos/Sources/App/Transport/Client.swift"));
        assert!(targets[1].contains("apps/macos/Sources/App/Transport/Client.swift"));
        assert!(targets[2].test);
        assert!(targets[2].contains("apps/macos/Tests/FeatureTests/Only.swift"));
        assert!(!targets[2].contains("apps/macos/Tests/FeatureTests/Other.swift"));
        assert!(over("swift-module-lines", "App", 10_000, 10_000).is_none());
        assert!(over("swift-module-lines", "App", 10_001, 10_000).is_some());
        assert!(over("swift-test-target-lines", "FeatureTests", 5_000, 5_000).is_none());
        assert!(over("swift-test-target-lines", "FeatureTests", 5_001, 5_000).is_some());
    }
}
