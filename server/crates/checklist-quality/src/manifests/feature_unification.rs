use super::Package;
use crate::Finding;

pub(super) const CRATE_NAME: &str = "checklist-dev-features";

/// Enforce that the opt-in dev/test feature-unification crate can never leak
/// dependencies or features into default or release builds (CL-850).
pub(super) fn findings(package: &Package) -> Vec<Finding> {
    if package.name != CRATE_NAME {
        return Vec::new();
    }
    let mut issues = Vec::new();
    for target in &package.targets {
        if target.kind.as_slice() != ["example"] || target.test {
            issues.push(Finding::new(
                "feature-unification-crate-target",
                format!("{}::{}", package.name, target.name),
                1,
                0,
            ));
        }
    }
    if package
        .features
        .get("default")
        .is_some_and(|entries| !entries.is_empty())
    {
        issues.push(Finding::new(
            "feature-unification-default-feature",
            &package.name,
            1,
            0,
        ));
    }
    for dep in &package.dependencies {
        if !dep.optional || dep.kind.is_some() {
            issues.push(Finding::new(
                "feature-unification-unconditional-dependency",
                format!("{}::{}", package.name, dep.name),
                1,
                0,
            ));
        }
    }
    issues
}

/// Only a valid feature-unification crate may declare dependencies solely to
/// activate unified Cargo features without importing them in Rust source.
pub(super) fn allows_unused_dependencies(package: &Package) -> bool {
    package.name == CRATE_NAME && findings(package).is_empty()
}

#[cfg(test)]
mod tests {
    use super::{CRATE_NAME, allows_unused_dependencies, findings};
    use crate::manifests::Package;

    fn valid_package() -> Package {
        serde_json::from_value(serde_json::json!({
            "name": CRATE_NAME,
            "id": CRATE_NAME,
            "version": "0.1.0",
            "manifest_path": "checklist-dev-features/Cargo.toml",
            "dependencies": [
                {"name": "tokio", "optional": true, "features": []},
                {"name": "checklist-server", "path": "../checklist-server", "optional": true, "features": []}
            ],
            "targets": [
                {"name": "unify", "src_path": "examples/unify.rs", "kind": ["example"], "test": false}
            ],
            "features": {
                "default": [],
                "unify-example": [],
                "difftest-fixture": ["checklist-server/difftest-fixture", "tokio/test-util"]
            }
        }))
        .unwrap()
    }

    #[test]
    fn accepts_valid_optional_example_only_feature_unification_crate() {
        let package = valid_package();
        assert!(findings(&package).is_empty());
        assert!(allows_unused_dependencies(&package));
    }

    #[test]
    fn rejects_unconditional_dependency_default_feature_or_library_target() {
        let mut unconditional = valid_package();
        unconditional.dependencies[0].optional = false;
        assert_eq!(
            findings(&unconditional)
                .iter()
                .map(|f| (f.rule.as_str(), f.subject.as_str()))
                .collect::<Vec<_>>(),
            [(
                "feature-unification-unconditional-dependency",
                "checklist-dev-features::tokio"
            )]
        );
        assert!(!allows_unused_dependencies(&unconditional));

        let mut with_default = valid_package();
        with_default
            .features
            .insert("default".into(), vec!["difftest-fixture".into()]);
        assert_eq!(
            findings(&with_default)
                .iter()
                .map(|f| f.rule.as_str())
                .collect::<Vec<_>>(),
            ["feature-unification-default-feature"]
        );
        assert!(!allows_unused_dependencies(&with_default));

        let mut with_lib = valid_package();
        with_lib.targets[0].kind = vec!["lib".into()];
        assert_eq!(
            findings(&with_lib)
                .iter()
                .map(|f| (f.rule.as_str(), f.subject.as_str()))
                .collect::<Vec<_>>(),
            [(
                "feature-unification-crate-target",
                "checklist-dev-features::unify"
            )]
        );
        assert!(!allows_unused_dependencies(&with_lib));
    }

    #[test]
    fn never_exempts_ordinary_crates() {
        let mut ordinary = valid_package();
        ordinary.name = "checklist-other".into();
        assert!(findings(&ordinary).is_empty());
        assert!(!allows_unused_dependencies(&ordinary));
    }
}
