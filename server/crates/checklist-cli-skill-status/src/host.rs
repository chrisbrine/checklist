//! Where Claude, Codex and Gemini/Antigravity discover user skills, as in
//! `script/skill_install/discovery.py`: a route is available only when its host folder exists.
//! Codex reads both `~/.agents/skills` and `~/.codex/skills`, so an existing copy is inspected
//! where it is; `install_skill.py --status` also reports a second copy and T3 profile links.

use serde_json::{Map, Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

const CODEX_ROUTES: [(&str, &str); 2] = [
    ("codex_user_agent_skills", ".agents"),
    ("codex_home_skills", ".codex"),
];

/// One host's managed skill folder and the facts about its discovery route.
pub(super) struct Route {
    pub(super) target: PathBuf,
    pub(super) unavailable_reason: Option<&'static str>,
    pub(super) facts: Map<String, Value>,
}

impl Route {
    fn new(host: &str, name: &str, target: PathBuf, reason: Option<&'static str>) -> Self {
        let facts = Map::from_iter([
            ("host".into(), json!(host)),
            ("path".into(), json!(target.to_string_lossy())),
            ("discovery_route".into(), json!(name)),
            ("route_available".into(), json!(reason.is_none())),
        ]);
        Self {
            target,
            unavailable_reason: reason,
            facts,
        }
    }
}

pub(super) fn discover(host: &str, home: &Path) -> Route {
    match host {
        "claude" => {
            let reason = (!home.join(".claude").is_dir())
                .then_some("the Claude folder ~/.claude is not present on this host");
            let target = home.join(".claude").join("skills").join("checklist");
            Route::new(host, "claude_user_skills", target, reason)
        }
        "codex" => discover_codex(home),
        _ => discover_gemini(home),
    }
}

fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// An existing copy first, then the first Codex folder that exists, so no second copy is made.
fn discover_codex(home: &Path) -> Route {
    let routes = CODEX_ROUTES.map(|(name, root)| (name, home.join(root)));
    let target = |root: &Path| root.join("skills").join("checklist");
    let existing = routes.iter().find(|(_, root)| present(&target(root)));
    let rooted = routes.iter().find(|(_, root)| root.is_dir());
    let (name, root) = existing.or(rooted).unwrap_or(&routes[0]);
    let reason = rooted
        .is_none()
        .then_some("the Codex folders ~/.agents and ~/.codex are not present on this host");
    Route::new("codex", name, target(root), reason)
}

fn discover_gemini(home: &Path) -> Route {
    let config_root = home.join(".gemini").join("config");
    let skills_root = config_root.join("skills");
    let reason = if !config_root.is_dir() {
        Some("the Gemini/Antigravity folder ~/.gemini/config is not present on this host")
    } else if present(&skills_root) && !skills_root.is_dir() {
        Some("the Gemini/Antigravity skills path ~/.gemini/config/skills is not a usable folder")
    } else {
        None
    };
    let target = skills_root.join("checklist");
    Route::new("gemini", "gemini_antigravity_skills", target, reason)
}
