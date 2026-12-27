//! Workspace git-remote and Sentry slug scope suggestion matching (`integration_scopes_list`, §7.2).

pub use checklist_integration_gitea::git_remote::{
    ParsedGitRemote, WorkspaceSuggestionHints, parse_git_config_remotes, parse_git_remote_url,
    suggest_scopes,
};
