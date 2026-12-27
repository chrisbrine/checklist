//! Pure git remote URL parser and workspace scope suggestion ranker (§7.2).

mod listing;
pub use listing::{annotate_scopes, project_discovery, valid_owner};

use std::collections::BTreeSet;

use checklist_integration_core::{ExternalScope, ExternalVisibility};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScopeSuggestion {
    pub canonical_id: String,
    pub display_name: String,
    pub visibility: ExternalVisibility,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_project_name: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkspaceSuggestionHints {
    pub git_remotes: Vec<(Option<String>, String)>,
    pub workspace_slugs: Vec<String>,
}

fn valid_remote_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl WorkspaceSuggestionHints {
    pub fn from_inputs(remotes: &[String], slug: Option<&str>) -> Self {
        let mut hints = Self::default();
        for raw in remotes {
            let pair = raw
                .split_once('=')
                .filter(|(name, _)| valid_remote_name(name));
            let entry = match pair {
                Some((name, url)) => (Some(name.to_owned()), url.to_owned()),
                None => (None, raw.to_owned()),
            };
            hints.git_remotes.push(entry);
        }
        hints.workspace_slugs.extend(slug.map(str::to_owned));
        hints
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedGitRemote {
    pub remote_name: Option<String>,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub canonical_scope: String,
}

pub fn suggest_scopes(
    prov: &str,
    conn_host: &str,
    scopes: &[ExternalScope],
    hints: &WorkspaceSuggestionHints,
) -> Vec<ScopeSuggestion> {
    let remotes: Vec<_> = hints
        .git_remotes
        .iter()
        .flat_map(|(n, u)| {
            if u.contains("[remote ") {
                parse_git_config_remotes(u)
            } else {
                parse_git_remote_url(u, n.as_deref()).into_iter().collect()
            }
        })
        .collect();
    let slugs: BTreeSet<String> = remotes
        .iter()
        .map(|r| r.repo.as_str())
        .chain(hints.workspace_slugs.iter().map(String::as_str))
        .flat_map(|s| [normalize_slug(s, true), normalize_slug(s, false)])
        .filter(|s| !s.is_empty())
        .collect();
    let (mut ranked, mut seen) = (Vec::new(), BTreeSet::new());
    for sc in scopes {
        if let Some((p, sug)) = match_scope(prov, conn_host, sc, &remotes, &slugs)
            && seen.insert(sug.canonical_id.to_ascii_lowercase())
        {
            ranked.push((p, sug));
        }
    }
    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.canonical_id.cmp(&b.1.canonical_id))
    });
    ranked.into_iter().map(|(_, s)| s).collect()
}

fn match_scope(
    prov: &str,
    ch: &str,
    sc: &ExternalScope,
    remotes: &[ParsedGitRemote],
    slugs: &BTreeSet<String>,
) -> Option<(u8, ScopeSuggestion)> {
    let tail = sc
        .canonical_id
        .rsplit('/')
        .next()
        .unwrap_or(&sc.canonical_id);
    if prov == "sentry" {
        let hit = [normalize_slug(tail, true), normalize_slug(tail, false)]
            .into_iter()
            .any(|s| !s.is_empty() && slugs.contains(&s));
        return hit.then(|| (1, make_suggestion(sc, "sentry_slug_match", None)));
    }
    let lower = sc.canonical_id.to_ascii_lowercase();
    let ch_l = ch.trim().to_ascii_lowercase();
    if let Some(r) = remotes.iter().find(|r| {
        (r.host == ch_l || (r.host == "github.com" && ch_l == "api.github.com"))
            && r.canonical_scope == lower
    }) {
        return Some((
            0,
            make_suggestion(sc, "git_remote_exact", r.remote_name.clone()),
        ));
    }
    let norm = normalize_slug(tail, true);
    if let Some(r) = remotes
        .iter()
        .find(|r| normalize_slug(&r.repo, true) == norm)
    {
        return Some((
            1,
            make_suggestion(sc, "git_remote_repo_slug", r.remote_name.clone()),
        ));
    }
    (!norm.is_empty() && slugs.contains(&norm))
        .then(|| (2, make_suggestion(sc, "workspace_slug", None)))
}

fn make_suggestion(
    sc: &ExternalScope,
    reason: &str,
    remote_name: Option<String>,
) -> ScopeSuggestion {
    ScopeSuggestion {
        canonical_id: sc.canonical_id.clone(),
        display_name: sc.display_name.clone(),
        visibility: sc.visibility,
        reason: reason.to_owned(),
        remote_name,
        linked_project_id: None,
        linked_project_name: None,
    }
}

pub fn parse_git_remote_url(raw: &str, remote_name: Option<&str>) -> Option<ParsedGitRemote> {
    let t = raw.trim();
    if t.is_empty() || t.chars().any(char::is_control) {
        return None;
    }
    let (host, path) = match ["https://", "http://", "ssh://"]
        .into_iter()
        .find_map(|p| t.strip_prefix(p))
    {
        Some(r) => split_scheme(r)?,
        None => split_scp(t)?,
    };
    let h = clean_host(host)?;
    let c = path.trim().trim_start_matches('/').trim_end_matches('/');
    let mut parts = c
        .strip_suffix(".git")
        .unwrap_or(c)
        .split('/')
        .filter(|s| !s.is_empty());
    let (owner, repo) = (
        parts.next()?.to_ascii_lowercase(),
        parts.next()?.to_ascii_lowercase(),
    );
    parts.next().is_none().then(|| ParsedGitRemote {
        remote_name: remote_name.map(str::to_owned),
        host: h,
        canonical_scope: format!("{owner}/{repo}"),
        owner,
        repo,
    })
}

pub fn parse_git_config_remotes(text: &str) -> Vec<ParsedGitRemote> {
    let (mut cur, mut out) = (None, Vec::new());
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') && line.ends_with(']') {
            cur = section_name(line);
            continue;
        }
        if let Some(ref name) = cur
            && let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("url")
            && let Some(p) = parse_git_remote_url(v, Some(name))
        {
            out.push(p);
        }
    }
    out
}

fn normalize_slug(raw: &str, keep_dash: bool) -> String {
    let (mut out, mut dash) = (String::new(), false);
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if keep_dash && !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

fn clean_host(host: &str) -> Option<String> {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let valid = !h.is_empty()
        && h.len() <= 253
        && h.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'));
    valid.then_some(h)
}

fn split_scheme(rest: &str) -> Option<(&str, &str)> {
    let (auth, path) = rest.split_once('/')?;
    let hp = match auth.rsplit_once('@') {
        Some((u, _)) if u.contains(':') => return None,
        Some((_, h)) => h,
        None => auth,
    };
    Some((hp.split(':').next().unwrap_or(hp), path))
}

fn split_scp(raw: &str) -> Option<(&str, &str)> {
    let (left, path) = raw.split_once(':')?;
    let host = left.rsplit_once('@').map_or(left, |(_, h)| h);
    (!host.contains('/')).then_some((host, path))
}

fn section_name(h: &str) -> Option<String> {
    let n = h
        .strip_prefix('[')?
        .strip_suffix(']')?
        .trim()
        .strip_prefix("remote ")?
        .trim()
        .strip_prefix('"')?
        .strip_suffix('"')?
        .trim();
    (!n.is_empty()).then(|| n.to_owned())
}
