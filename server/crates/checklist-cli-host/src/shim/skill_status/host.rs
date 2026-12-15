//! Per-host skill discovery and classification for Claude, Codex and Gemini (CL-330).

use super::tree::{
    RECEIPT_NAME, SKILL_NAME, parse_file_map, receipt_refs_present, skill_name, tree_files,
    tree_hash,
};
use super::{RowState, Spec, finish_row};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Default)]
struct T3Profiles {
    total: usize,
    linked_to_global: usize,
    unlinked: usize,
    unlinked_with_checklist: usize,
}

pub(super) fn inspect_host(host: &str, home: &Path, target: &Path, spec: &Spec<'_>) -> Value {
    let route = match host {
        "claude" => "claude_user_skills",
        "codex" => "codex_user_skills",
        _ => "gemini_antigravity_skills",
    };
    let mut row = Map::from_iter([
        ("host".into(), json!(host)),
        ("path".into(), json!(target.to_string_lossy())),
        ("discovery_route".into(), json!(route)),
        ("route_available".into(), json!(true)),
    ]);
    if let Some(unavailable) = populate_discovery(host, home, &mut row) {
        return finish_row(
            row,
            RowState("unavailable", "unavailable", false, false, &unavailable),
            spec,
        );
    }
    let Ok(meta) = fs::symlink_metadata(target) else {
        return finish_row(
            row,
            RowState("missing", "missing", false, false, "no skill folder"),
            spec,
        );
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return inspect_non_dir(row, target, meta.file_type().is_symlink(), spec);
    }
    inspect_existing_dir(row, target, spec)
}

fn populate_discovery(host: &str, home: &Path, row: &mut Map<String, Value>) -> Option<String> {
    if host == "claude" {
        row.insert(
            "host_root_present".into(),
            json!(home.join(".claude").is_dir()),
        );
        return None;
    }
    if host == "codex" {
        let present = home.join(".agents").is_dir() || home.join(".codex").is_dir();
        row.insert("host_root_present".into(), json!(present));
        if let Some(alt) = inspect_alternate(&home.join(".codex/skills/checklist")) {
            row.insert("alternate_discovery".into(), alt);
        }
        return None;
    }
    populate_gemini_discovery(home, row)
}

fn populate_gemini_discovery(home: &Path, row: &mut Map<String, Value>) -> Option<String> {
    let config_root = home.join(".gemini/config");
    let skills_root = config_root.join("skills");
    if let Some(profiles) = inspect_t3_profiles(home, &skills_root) {
        row.insert("t3_profiles".into(), profiles);
    }
    if !config_root.is_dir() {
        row.insert("route_available".into(), json!(false));
        row.insert("host_root_present".into(), json!(false));
        return Some(
            "Gemini/Antigravity config root (~/.gemini/config) is not present on this host".into(),
        );
    }
    row.insert("host_root_present".into(), json!(true));
    if fs::symlink_metadata(&skills_root).is_ok() && !skills_root.is_dir() {
        row.insert("route_available".into(), json!(false));
        return Some(
            "Gemini/Antigravity skills path (~/.gemini/config/skills) is not a usable folder"
                .into(),
        );
    }
    None
}

fn inspect_t3_profiles(home: &Path, global_skills: &Path) -> Option<Value> {
    let entries = fs::read_dir(home.join(".t3/userdata/providers/antigravity")).ok()?;
    let resolved_global = fs::canonicalize(global_skills).ok();
    let mut counts = T3Profiles::default();
    for entry in entries.flatten() {
        let hex64 =
            |s: &str| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !entry.file_name().to_str().is_some_and(hex64) || !entry.path().is_dir() {
            continue;
        }
        counts.total += 1;
        record_t3_profile(
            &entry.path().join("config/skills"),
            resolved_global.as_deref(),
            &mut counts,
        );
    }
    (counts.total > 0).then(|| {
        json!({
            "total": counts.total,
            "linked_to_global": counts.linked_to_global,
            "unlinked": counts.unlinked,
            "unlinked_with_checklist": counts.unlinked_with_checklist,
        })
    })
}

fn record_t3_profile(skills_dir: &Path, resolved_global: Option<&Path>, counts: &mut T3Profiles) {
    let linked = resolved_global
        .zip(fs::canonicalize(skills_dir).ok())
        .is_some_and(|(g, s)| g == s.as_path());
    if linked {
        counts.linked_to_global += 1;
    } else {
        counts.unlinked += 1;
        counts.unlinked_with_checklist +=
            usize::from(skills_dir.join("checklist/SKILL.md").is_file());
    }
}

fn inspect_alternate(path: &Path) -> Option<Value> {
    let meta = fs::symlink_metadata(path).ok()?;
    let mut info = Map::from_iter([
        ("path".into(), json!(path.to_string_lossy())),
        ("present".into(), json!(true)),
        ("is_symlink".into(), json!(meta.file_type().is_symlink())),
    ]);
    if path.is_dir() {
        info.insert("skill_name".into(), json!(skill_name(path)));
        let digest = fs::canonicalize(path)
            .ok()
            .and_then(|p| tree_files(&p).ok())
            .map(|f| tree_hash(&f));
        info.insert("digest".into(), json!(digest));
    }
    Some(Value::Object(info))
}

fn inspect_non_dir(
    mut row: Map<String, Value>,
    target: &Path,
    is_link: bool,
    spec: &Spec<'_>,
) -> Value {
    if is_link
        && let Ok(resolved) = fs::canonicalize(target)
        && skill_name(&resolved).as_deref() == Some(SKILL_NAME)
        && let Ok(files) = tree_files(&resolved)
    {
        let digest = tree_hash(&files);
        let matched = spec.expected_digest.is_none_or(|exp| exp == digest);
        row.insert("symlink_target".into(), json!(resolved.to_string_lossy()));
        row.insert("skill_digest".into(), json!(digest));
        let avail = if matched { "available" } else { "drifted" };
        let msg = "symlinked checklist skill; not managed directly";
        return finish_row(row, RowState("symlinked", avail, true, matched, msg), spec);
    }
    let msg = "the target is a link or not a folder; not managed by this script";
    finish_row(
        row,
        RowState("foreign", "unavailable", false, false, msg),
        spec,
    )
}

fn inspect_existing_dir(mut row: Map<String, Value>, target: &Path, spec: &Spec<'_>) -> Value {
    let files = match tree_files(target) {
        Ok(files) => files,
        Err(error) => {
            return finish_row(
                row,
                RowState("unreadable", "unavailable", false, false, &error),
                spec,
            );
        }
    };
    let digest = tree_hash(&files);
    row.insert("skill_digest".into(), json!(digest));
    let receipt_path = target.join(RECEIPT_NAME);
    if !receipt_path.exists() {
        let state = if skill_name(target).as_deref() == Some(SKILL_NAME) {
            RowState(
                "unmanaged",
                "drifted",
                true,
                false,
                "no receipt; SKILL.md names the checklist skill",
            )
        } else {
            RowState(
                "foreign",
                "unavailable",
                false,
                false,
                "no receipt and SKILL.md does not name checklist",
            )
        };
        return finish_row(row, state, spec);
    }
    let Some(receipt) = fs::read_to_string(&receipt_path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
    else {
        return finish_row(
            row,
            RowState(
                "unreadable_receipt",
                "unavailable",
                false,
                false,
                "the receipt is unreadable",
            ),
            spec,
        );
    };
    classify_receipted(row, target, &files, &digest, &receipt, spec)
}

fn classify_receipted(
    mut row: Map<String, Value>,
    target: &Path,
    files: &BTreeMap<String, String>,
    digest: &str,
    receipt: &Value,
    spec: &Spec<'_>,
) -> Value {
    let Some(receipt_files) = parse_file_map(receipt.get("files")) else {
        let msg = "receipt has no file hash map";
        return finish_row(
            row,
            RowState("unreadable_receipt", "unavailable", false, false, msg),
            spec,
        );
    };
    row.insert(
        "skill_version".into(),
        receipt.get("skill_version").cloned().unwrap_or(Value::Null),
    );
    row.insert(
        "installed_server_contract".into(),
        receipt
            .get("server_contract")
            .cloned()
            .unwrap_or(Value::Null),
    );
    let state = if *files != receipt_files {
        let ok = skill_name(target).as_deref() == Some(SKILL_NAME);
        let msg = "the files differ from the receipt (a user change)";
        RowState("locally_modified", "modified", ok, false, msg)
    } else {
        matched_receipt_state(files, digest, receipt, spec)
    };
    finish_row(row, state, spec)
}

fn matched_receipt_state(
    files: &BTreeMap<String, String>,
    digest: &str,
    receipt: &Value,
    spec: &Spec<'_>,
) -> RowState<'static> {
    let refs_ok = receipt_refs_present(receipt, files);
    let contract_ok = receipt["server_contract"]["server_version"].as_str()
        == Some(spec.server_version)
        && receipt["server_contract"]["mcp_protocol"].as_str() == Some(spec.mcp_protocol);
    let digest_ok = spec.expected_digest.is_none_or(|exp| exp == digest);
    if refs_ok && contract_ok && digest_ok {
        return RowState(
            "current",
            "available",
            true,
            true,
            "the receipt and server contract match",
        );
    }
    let reason = if !refs_ok {
        "installed manifest is missing recorded references"
    } else if !contract_ok {
        "the receipt server contract differs from the current contract"
    } else {
        "the installed skill digest differs from the source"
    };
    RowState("stale", "drifted", refs_ok, false, reason)
}
