//! Lexical workspace matching for recorded Codex working directories.

/// Approved and excluded lexical roots for recorded Codex working directories.
#[derive(Clone, Copy, Debug)]
pub struct WorkspaceScope<'a> {
    /// Roots under which a recorded working directory is allowed.
    pub allowed: &'a [&'a str],
    /// Roots excluded even when they lie beneath an allowed root.
    pub excluded: &'a [&'a str],
}

impl<'a> WorkspaceScope<'a> {
    /// Allow any clean path beneath `allowed` with no exclusions.
    pub const fn allow(allowed: &'a [&'a str]) -> Self {
        Self {
            allowed,
            excluded: &[],
        }
    }
}

/// Whether a path has an absolute, unambiguous lexical form.
pub fn clean_absolute(path: &str) -> bool {
    path == "/"
        || !path.chars().any(char::is_control)
            && path
                .strip_prefix('/')
                .is_some_and(|rest| rest.split('/').all(|part| !matches!(part, "" | "." | "..")))
}

fn matches_root(cwd: &str, root: &str) -> bool {
    if root == "/" {
        return true;
    }
    let root = root.trim_end_matches('/');
    !root.is_empty()
        && (cwd == root
            || cwd
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('/')))
}

fn matches_any(cwd: &str, roots: &[&str]) -> bool {
    roots.iter().any(|root| matches_root(cwd, root))
}

pub(crate) fn in_scope(cwd: &str, scope: WorkspaceScope<'_>) -> bool {
    clean_absolute(cwd) && matches_any(cwd, scope.allowed) && !matches_any(cwd, scope.excluded)
}
