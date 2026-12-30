//! App prompt and server-generated provider prompt auditor for CL-662.

use super::catalog::{CatalogSnapshot, Finding, FindingKind, repo_root};
use super::skill_tokens::{
    extract_backtick_identifiers, extract_inline_json_keys, is_ident, looks_like_command,
};
use std::fs;

/// A single extracted prompt surface with its file path, expected primary command,
/// declared argument keys, and rendered/template instruction text.
pub(crate) struct PromptSurface {
    pub(crate) file: String,
    pub(crate) command: String,
    pub(crate) text: String,
    pub(crate) declared_args: Vec<String>,
    pub(crate) requires_mcp_retry_rule: bool,
}

/// Audit the shared desktop and browser command prompts against the live catalog.
pub(crate) fn audit_repo_app_prompts(catalog: &CatalogSnapshot) -> Vec<Finding> {
    let repo = repo_root();
    let mut findings = Vec::new();
    for surface in load_setup_surfaces(&repo) {
        audit_prompt_surface(&surface, catalog, &mut findings);
    }
    audit_web_prompts(&repo, catalog, &mut findings);
    findings
}

/// Audit a server-generated `review_prepare` instruction for a provider (`claude`, `codex`, `gemini`).
pub(crate) fn audit_generated_review_prompt(
    provider: &str,
    instruction: &str,
    catalog: &CatalogSnapshot,
) -> Vec<Finding> {
    let file = format!("server:review_prepare({provider})");
    let mut findings = Vec::new();
    if !instruction.contains(provider) {
        findings.push(Finding::new(
            FindingKind::MismatchedRetryRule,
            &file,
            "review_prepare",
            format!("generated instruction omits requested provider `{provider}`"),
        ));
    }
    let declared_args = extract_inline_json_keys(instruction);
    let surface = PromptSurface {
        file: file.clone(),
        command: "review_context".into(),
        text: instruction.to_owned(),
        declared_args,
        requires_mcp_retry_rule: true,
    };
    audit_prompt_surface(&surface, catalog, &mut findings);
    for expected in ["work_claim", "command_status"] {
        if !instruction.contains(expected) {
            findings.push(Finding::new(
                FindingKind::MismatchedRetryRule,
                &file,
                expected,
                format!("generated review_prepare instruction omits `{expected}`"),
            ));
        }
    }
    findings
}

/// Core reusable prompt auditor — also exercised by negative-fixture tests.
pub(crate) fn audit_prompt_surface(
    surface: &PromptSurface,
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) {
    check_primary_command_and_args(surface, catalog, findings);
    check_cited_backtick_commands(surface, catalog, findings);
    check_prompt_retry_rules(surface, catalog, findings);
    check_forbidden_stale_args(surface, findings);
}

fn check_primary_command_and_args(
    surface: &PromptSurface,
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) {
    if surface.command.is_empty() {
        return;
    }
    let Some(spec) = catalog.tools.get(&surface.command) else {
        findings.push(Finding::new(
            FindingKind::UnsupportedMethod,
            &surface.file,
            &surface.command,
            format!("prompt targets unsupported method `{}`", surface.command),
        ));
        return;
    };
    for arg in &surface.declared_args {
        if !spec.properties.contains(arg) {
            findings.push(Finding::new(
                FindingKind::StaleArgument,
                &surface.file,
                &surface.command,
                format!(
                    "prompt passes undeclared/stale argument `{arg}` to `{}`",
                    surface.command
                ),
            ));
        }
    }
}

fn check_cited_backtick_commands(
    surface: &PromptSurface,
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) {
    for tok in extract_backtick_identifiers(&surface.text) {
        if looks_like_command(&tok) && !catalog.tools.contains_key(&tok) {
            findings.push(Finding::new(
                FindingKind::UnsupportedMethod,
                &surface.file,
                tok.clone(),
                format!("prompt cites unsupported MCP command `{tok}`"),
            ));
        }
    }
    for word in surface
        .text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
    {
        if is_ident(word) && looks_like_command(word) && !catalog.tools.contains_key(word) {
            push_unique_unsupported(&surface.file, word, findings);
        }
    }
}

fn push_unique_unsupported(file: &str, word: &str, findings: &mut Vec<Finding>) {
    let dup = findings
        .iter()
        .any(|f| f.file == file && f.command == word && f.kind == FindingKind::UnsupportedMethod);
    if !dup {
        findings.push(Finding::new(
            FindingKind::UnsupportedMethod,
            file,
            word,
            format!("prompt text references unsupported command `{word}`"),
        ));
    }
}

fn check_prompt_retry_rules(
    surface: &PromptSurface,
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) {
    let lower = surface.text.to_ascii_lowercase();
    for bad in [
        "generate a fresh uuid",
        "generate a new uuid",
        "fresh uuid command_id",
        "always pass a new command_id",
        "supply a client uuid",
    ] {
        if lower.contains(bad) {
            findings.push(Finding::new(
                FindingKind::MismatchedRetryRule,
                &surface.file,
                "command_id",
                format!("prompt contradicts server retry rule: `{bad}`"),
            ));
        }
    }
    if !surface.requires_mcp_retry_rule {
        return;
    }
    if catalog
        .instructions
        .contains("Omit command_id on new writes")
        && !lower.contains("omit `command_id`")
        && !lower.contains("omit command_id")
    {
        findings.push(Finding::new(
            FindingKind::MismatchedRetryRule,
            &surface.file,
            &surface.command,
            "prompt omits required `omit command_id` guidance for fresh MCP writes",
        ));
    }
    if !lower.contains("command_status") && !lower.contains("project_resolve") {
        findings.push(Finding::new(
            FindingKind::MismatchedRetryRule,
            &surface.file,
            &surface.command,
            "prompt omits lost-reply reconciliation guidance (`command_status` / `project_resolve`)",
        ));
    }
}

fn check_forbidden_stale_args(surface: &PromptSurface, findings: &mut Vec<Finding>) {
    let lower = surface.text.to_ascii_lowercase();
    let mentions_workspace_path = lower.contains("workspace_path");
    if mentions_workspace_path
        && !lower.contains("no `workspace_path`")
        && !lower.contains("refuses `workspace_path`")
    {
        findings.push(Finding::new(
            FindingKind::StaleArgument,
            &surface.file,
            &surface.command,
            "prompt references removed argument `workspace_path` without forbidding it",
        ));
    }
    let mentions_root_path = lower.contains("root_path");
    if mentions_root_path
        && !lower.contains("no `root_path`")
        && !lower.contains("omitting `root_path`")
    {
        findings.push(Finding::new(
            FindingKind::StaleArgument,
            &surface.file,
            &surface.command,
            "prompt references removed argument `root_path` without forbidding it",
        ));
    }
}

fn load_setup_surfaces(repo: &std::path::Path) -> Vec<PromptSurface> {
    let file = "apps/web/project-guidance.js";
    let source = read_rel(repo, file);
    [
        ("createKeys", "createInstruction", "project_create"),
        (
            "bindKeys",
            "workspaceBindInstruction",
            "project_workspace_bind",
        ),
    ]
    .into_iter()
    .map(|(keys, function, method)| {
        let marker = format!("const {keys} = ");
        let raw = source
            .lines()
            .find_map(|line| line.strip_prefix(&marker))
            .expect("missing project argument allowlist");
        let declared_args: Vec<String> = serde_json::from_str(raw.trim_end_matches(';')).unwrap();
        let marker = format!("export function {function}(");
        let (_, body) = source.split_once(&marker).expect("missing setup prompt");
        let text = body.split_once("\n}").unwrap().0;
        assert!(text.contains(keys) && text.contains(method) && !declared_args.is_empty());
        PromptSurface {
            file: file.into(),
            command: method.into(),
            text: text.into(),
            declared_args,
            requires_mcp_retry_rule: true,
        }
    })
    .collect()
}

fn audit_web_prompts(
    repo: &std::path::Path,
    catalog: &CatalogSnapshot,
    findings: &mut Vec<Finding>,
) {
    let host_rel = "apps/web/host.js";
    let host_src = read_rel(repo, host_rel);
    for method in [
        "human_request_snooze",
        "human_request_cancel",
        "message_send",
    ] {
        if host_src.contains(method) && !catalog.tools.contains_key(method) {
            findings.push(Finding::new(
                FindingKind::UnsupportedMethod,
                host_rel,
                method,
                format!("web host writeMethods cites unsupported method `{method}`"),
            ));
        }
    }
    let write_rel = "apps/web/write-view.js";
    let write_src = read_rel(repo, write_rel);
    if !write_src.contains("the retry is safe and cannot apply it twice") {
        findings.push(Finding::new(
            FindingKind::MismatchedRetryRule,
            write_rel,
            "command_id",
            "web write-view missing idempotent retry guidance",
        ));
    }
    if !write_src
        .to_ascii_lowercase()
        .contains("the agent has not acknowledged it yet")
    {
        findings.push(Finding::new(
            FindingKind::MismatchedRetryRule,
            write_rel,
            "message_send",
            "web write-view missing queued-vs-acknowledged honesty copy",
        ));
    }
}

fn read_rel(repo: &std::path::Path, rel: &str) -> String {
    fs::read_to_string(repo.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}
