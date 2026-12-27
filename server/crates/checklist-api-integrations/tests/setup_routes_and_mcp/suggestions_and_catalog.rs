//! Workspace git-remote scope suggestion & closed `CL-638` MCP catalog invariant tests.

use std::collections::{BTreeMap, BTreeSet};

use super::mcp_helper::find_integration_tool;
use checklist_api_integrations::catalog::integration_mcp_tools;
use checklist_api_integrations::suggestions::{
    WorkspaceSuggestionHints, parse_git_config_remotes, parse_git_remote_url, suggest_scopes,
};
use checklist_integration_core::{ExternalScope, ExternalVisibility};

const INTEGRATION_WORK_TOOLS: &[&str] = &[
    "integration_check_start",
    "integration_list",
    "integration_status",
];
const INTEGRATION_ADMIN_TOOLS: &[&str] = &[
    "integration_connect",
    "integration_connection_edit",
    "integration_disconnect",
    "integration_link_create",
    "integration_link_edit",
    "integration_link_preview",
    "integration_link_remove",
    "integration_providers",
    "integration_scopes_list",
    "integration_settings_save",
];
const INTEGRATION_RULE_GATED_TOOLS: &[&str] = &[
    "integration_link_create",
    "integration_link_edit",
    "integration_link_preview",
    "integration_link_remove",
];

const TOP_LEVEL_COMBINATORS: [&str; 7] = ["oneOf", "anyOf", "allOf", "not", "if", "then", "else"];
const SHARED_TEXT: [&str; 6] = [
    "Potentially long work",
    "Reuse the original command_id for replay",
    "Reuse the original command ID for replay",
    "owner_only refuses with HUMAN_CHANNEL_REQUIRED",
    "Recorded as an agent action",
    "in the authenticated project scope",
];

#[test]
fn parses_gitea_origin_github_mirror_and_ssh_git_remotes() {
    let gitea = parse_git_remote_url(
        "https://git.nalgrove.home.arpa/chris/checklist.git",
        Some("origin"),
    )
    .expect("gitea https");
    assert_eq!(gitea.host, "git.nalgrove.home.arpa");
    assert_eq!(gitea.canonical_scope, "chris/checklist");
    assert_eq!(gitea.remote_name.as_deref(), Some("origin"));

    let gh_scp =
        parse_git_remote_url("git@github.com:ChrisBrine/Checklist.git", Some("github")).unwrap();
    assert_eq!(gh_scp.host, "github.com");
    assert_eq!(gh_scp.canonical_scope, "chrisbrine/checklist");

    let gh_ssh =
        parse_git_remote_url("ssh://git@github.com:22/acme/sudoku.git", Some("mirror")).unwrap();
    assert_eq!(gh_ssh.host, "github.com");
    assert_eq!(gh_ssh.canonical_scope, "acme/sudoku");

    // Rejects embedded basic-auth credentials in remote URLs.
    assert!(parse_git_remote_url("https://user:ghp_secret@github.com/a/b.git", None).is_none());

    let cfg = r#"
[core]
    bare = false
[remote "origin"]
    url = https://git.nalgrove.home.arpa/chris/checklist.git
[remote "github"]
    url = git@github.com:chrisbrine/checklist.git
"#;
    let remotes = parse_git_config_remotes(cfg);
    assert_eq!(remotes.len(), 2);
    assert_eq!(remotes[0].canonical_scope, "chris/checklist");
    assert_eq!(remotes[1].canonical_scope, "chrisbrine/checklist");
}

#[test]
fn suggest_scopes_ranks_gitea_github_and_sentry_slug_matches() {
    let hints = WorkspaceSuggestionHints {
        git_remotes: vec![
            (
                Some("origin".into()),
                "https://git.nalgrove.home.arpa/chris/checklist.git".into(),
            ),
            (
                Some("github".into()),
                "git@github.com:chrisbrine/checklist.git".into(),
            ),
        ],
        workspace_slugs: vec!["Checklist".into()],
    };

    let mut pub_scope = scope("chrisbrine/checklist", "api.github.com");
    pub_scope.visibility = ExternalVisibility::Public;
    let gh_scopes = vec![
        scope("chrisbrine/other", "api.github.com"),
        pub_scope,
        scope("acme/checklist", "api.github.com"),
    ];
    let gh_sugs = suggest_scopes("github", "api.github.com", &gh_scopes, &hints);
    assert_eq!(gh_sugs.len(), 2);
    assert_eq!(gh_sugs[0].canonical_id, "chrisbrine/checklist");
    assert_eq!(gh_sugs[0].visibility, ExternalVisibility::Public);
    assert_eq!(gh_sugs[0].reason, "git_remote_exact");
    assert_eq!(gh_sugs[1].canonical_id, "acme/checklist");
    assert_eq!(gh_sugs[1].visibility, ExternalVisibility::Private);
    assert_eq!(gh_sugs[1].reason, "git_remote_repo_slug");

    let gitea_scopes = vec![
        scope("chris/checklist", "git.nalgrove.home.arpa"),
        scope("chris/unrelated", "git.nalgrove.home.arpa"),
    ];
    let gt_sugs = suggest_scopes("gitea", "git.nalgrove.home.arpa", &gitea_scopes, &hints);
    assert_eq!(gt_sugs.len(), 1);
    assert_eq!(gt_sugs[0].canonical_id, "chris/checklist");
    assert_eq!(gt_sugs[0].remote_name.as_deref(), Some("origin"));

    let sentry_scopes = vec![
        scope("acme/checklist", "sentry.io"),
        scope("acme/billing", "sentry.io"),
    ];
    let se_sugs = suggest_scopes("sentry", "sentry.io", &sentry_scopes, &hints);
    assert_eq!(se_sugs.len(), 1);
    assert_eq!(se_sugs[0].canonical_id, "acme/checklist");
    assert_eq!(se_sugs[0].reason, "sentry_slug_match");
}

#[test]
fn closed_mcp_catalog_meets_all_cl638_invariants_and_excludes_links_resume() {
    let tools = integration_mcp_tools();
    assert_eq!(tools.len(), 13);
    assert!(
        tools.windows(2).all(|w| w[0].name < w[1].name),
        "must be sorted"
    );
    assert!(
        find_integration_tool("integration_links_resume").is_none(),
        "owner-only integration_links_resume must never appear in agent MCP catalog"
    );
    let names: BTreeSet<&str> = tools.iter().map(|t| t.name).collect();
    let expected: BTreeSet<&str> = INTEGRATION_WORK_TOOLS
        .iter()
        .chain(INTEGRATION_ADMIN_TOOLS.iter())
        .copied()
        .collect();
    assert_eq!(names, expected);
    for tool in &tools {
        assert_tool_cl638_invariants(tool);
    }
}

fn assert_tool_cl638_invariants(tool: &checklist_api_integrations::catalog::IntegrationMcpTool) {
    let def = tool.definition();
    let desc = def["description"].as_str().unwrap();
    let prefix = format!("{}: ", tool.set.label());
    assert!(desc.starts_with(&prefix), "{} missing prefix", tool.name);
    assert!(desc.len() <= 900, "{} description too long", tool.name);
    assert!(
        SHARED_TEXT.iter().all(|s| !desc.contains(s)),
        "{} contains shared text",
        tool.name
    );

    let marker = "Needs agent_rule_changes (else HUMAN_CHANNEL_REQUIRED).";
    let should_gate = INTEGRATION_RULE_GATED_TOOLS.contains(&tool.name);
    assert_eq!(tool.requires_rule_changes, should_gate, "{}", tool.name);
    assert_eq!(desc.contains(marker), should_gate, "{}", tool.name);

    let schema = &def["inputSchema"];
    assert_eq!(schema["type"], "object", "{}", tool.name);
    assert_eq!(schema["additionalProperties"], false, "{}", tool.name);
    assert!(
        TOP_LEVEL_COMBINATORS
            .iter()
            .all(|c| schema.get(c).is_none()),
        "{} has top-level combinator",
        tool.name
    );
    assert!(
        schema["properties"].get("command_id").is_none(),
        "{} must omit command_id on published schema",
        tool.name
    );
    assert_eq!(def["annotations"]["readOnlyHint"], tool.read_only);
    assert_eq!(def["annotations"]["openWorldHint"], false);
}

fn scope(id: &str, host: &str) -> ExternalScope {
    ExternalScope {
        canonical_id: id.into(),
        display_name: id.into(),
        visibility: ExternalVisibility::Private,
        host: host.into(),
        metadata: BTreeMap::new(),
    }
}

#[test]
fn all_integration_refusal_codes_round_trip_through_read_error_and_status() {
    use checklist_api_integrations::error::{ApiError, status_for_wire_code};
    use checklist_integration_core::IntegrationRefusalCode as R;
    use checklist_store_projects::ReadError;

    let all = [
        R::IntegrationProviderUnknown,
        R::IntegrationProviderDisabled,
        R::IntegrationCredentialInMcpArg,
        R::IntegrationCredentialHandleInvalid,
        R::IntegrationCredentialValidationFailed,
        R::IntegrationScopeAlreadyLinked,
        R::IntegrationItemAlreadyLinked,
        R::IntegrationLinkPausedRestore,
        R::IntegrationCheckIntervalInvalid,
        R::IntegrationActionUnsupported,
        R::IntegrationEdgeUnavailable,
        R::IntegrationWebhookSignatureInvalid,
        R::IntegrationOwnerOrOrchestratorRequired,
        R::HumanChannelRequired,
    ];
    for code in all {
        let err = ApiError::from(code).into_read_error();
        let ReadError::Rule(wire, _) = err else {
            panic!("expected ReadError::Rule for {code}");
        };
        assert_eq!(wire, code.as_str(), "static_wire_code dropped {code}");
        assert_eq!(
            status_for_wire_code(wire).as_u16(),
            code.http_status(),
            "status mismatch for {code}"
        );
    }
}
