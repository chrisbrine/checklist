//! Which captured source paths are project instructions (CL-627).

/// A file named `AGENTS.md` or `CLAUDE.md` at any depth, or a Markdown file
/// directly in a `docs/agents/` folder at any depth. That folder holds the long
/// rules an AGENTS.md links, so an edit there is an instruction change too.
/// Other linked files are ordinary sources.
pub fn is_project_instruction(path: &str) -> bool {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    matches!(name, "AGENTS.md" | "CLAUDE.md")
        || (name.len() > ".md".len()
            && name.ends_with(".md")
            && (folder == "docs/agents" || folder.ends_with("/docs/agents")))
}

#[cfg(test)]
mod tests {
    use super::is_project_instruction;

    #[test]
    fn instruction_names_and_agent_rule_folders_are_instructions() {
        for path in [
            "AGENTS.md",
            "server/CLAUDE.md",
            "docs/agents/project-rules-work.md",
            "apps/web/docs/agents/rules.md",
        ] {
            assert!(is_project_instruction(path), "{path}");
        }
        for path in [
            "README.md",
            "docs/domain.md",
            "docs/agents/.md",
            "docs/agents/notes.txt",
            "docs/agents/deeper/rules.md",
            "mydocs/agents/rules.md",
            "docs/agents",
            "agents.md",
        ] {
            assert!(!is_project_instruction(path), "{path}");
        }
    }
}
