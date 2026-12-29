//! Support for comparing the Rust and Swift services.

pub mod invocation;
pub mod pages;

/// Shared dev/test feature-unification Cargo flags (CL-850).
pub const DEV_FEATURES_ARGS: [&str; 4] = [
    "-p",
    "checklist-dev-features",
    "--features",
    "checklist-dev-features/difftest-fixture",
];

pub mod comparison {
    /// Compares operation sequences without treating reordered operations as equal.
    pub fn matches<T: PartialEq>(expected: &[T], actual: &[T]) -> bool {
        expected == actual
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    #[test]
    fn comparison_preserves_order() {
        assert!(super::comparison::matches(&["a", "b"], &["a", "b"]));
        assert!(!super::comparison::matches(&["a", "b"], &["b", "a"]));
    }

    #[cfg(unix)]
    #[test]
    fn difftest_cargo_child_process_inherits_no_package_env() {
        assert_eq!(
            std::env::var("CARGO_PKG_NAME").as_deref(),
            Ok("checklist-difftest")
        );
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let env_dump = checklist_quality_compiler::cargo_command("/usr/bin/env")
            .output()
            .expect("spawn env dump");
        assert!(env_dump.status.success());
        for entry in String::from_utf8_lossy(&env_dump.stdout).lines() {
            let key = entry.split('=').next().unwrap_or_default();
            assert!(
                !checklist_quality_compiler::is_package_cargo_env(std::ffi::OsStr::new(key)),
                "difftest child inherited leaked env var {key}"
            );
        }
    }

    #[test]
    fn quality_and_difftest_never_spawn_raw_cargo_commands() {
        let crates_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut files = Vec::new();
        for name in [
            "checklist-quality-compiler",
            "checklist-quality",
            "checklist-difftest",
        ] {
            collect_rust_files(&crates_root.join(name), &mut files);
        }
        let mut violations = Vec::new();
        for file in files {
            check_raw_cargo_spawns(crates_root, &file, &mut violations);
        }
        assert!(
            violations.is_empty(),
            "found raw Cargo Command::new calls bypassing checklist_quality_compiler::cargo_command:\n{}",
            violations.join("\n")
        );
    }

    fn collect_rust_files(directory: &Path, output: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(directory).unwrap() {
            visit_entry(entry.unwrap().path(), output);
        }
    }

    fn visit_entry(path: PathBuf, output: &mut Vec<PathBuf>) {
        if path.is_dir() {
            collect_rust_files(&path, output);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            output.push(path);
        }
    }

    fn check_raw_cargo_spawns(crates_root: &Path, file: &Path, violations: &mut Vec<String>) {
        let rel = file.strip_prefix(crates_root).unwrap().to_string_lossy();
        let text = fs::read_to_string(file).unwrap();
        let found = text
            .lines()
            .enumerate()
            .filter(|(_, line)| has_raw_cargo_spawn(line))
            .map(|(index, line)| format!("{rel}:{}: {}", index + 1, line.trim()));
        violations.extend(found);
    }

    fn has_raw_cargo_spawn(line: &str) -> bool {
        let code = line.split("//").next().unwrap_or_default();
        code.contains("Command::new(\"cargo\")") || code.contains("Command::new(env!(\"CARGO\"))")
    }
}
