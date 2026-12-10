//! Pure path helpers for Antigravity (Gemini) conversation database lookup.

use std::path::Path;
use uuid::Uuid;

/// Resolve Antigravity's `conversations/` directory from its command-line flags and `HOME`.
pub fn conversations_dir(args: &[String], home: &str) -> String {
    let home = home.trim_end_matches('/');
    let gemini_dir = flag_value(args, "--gemini-dir", "--gemini_dir").map_or_else(
        || format!("{home}/.gemini"),
        |value| resolve_under(home, value),
    );
    let app_data = flag_value(args, "--app-data-dir", "--app_data_dir").map_or_else(
        || format!("{}/antigravity-cli", gemini_dir.trim_end_matches('/')),
        |value| resolve_under(&gemini_dir, value),
    );
    format!("{}/conversations/", app_data.trim_end_matches('/'))
}

/// Extract the unique Antigravity conversation UUID from a `<uuid>.db` descriptor path
/// under `conversations_dir`.
pub fn conversation_from_path(path: &str, conversations_dir: &str) -> Option<Uuid> {
    let relative = path.strip_prefix(conversations_dir)?;
    if relative.contains('/') {
        return None;
    }
    let stem = relative.strip_suffix(".db")?;
    (stem.len() == 36)
        .then(|| Uuid::parse_str(stem).ok())?
        .filter(|id| !id.is_nil())
}

fn flag_value<'a>(args: &'a [String], hyphen: &str, underscore: &str) -> Option<&'a str> {
    let mut iter = args.iter().skip(1);
    let mut value = None;
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if arg == hyphen || arg == underscore {
            value = iter.next().map(String::as_str).filter(|v| !v.is_empty());
        } else if let Some(rest) = inline_flag(arg, hyphen).or_else(|| inline_flag(arg, underscore))
        {
            value = Some(rest);
        }
    }
    value
}

fn inline_flag<'a>(arg: &'a str, flag: &str) -> Option<&'a str> {
    arg.strip_prefix(flag)?
        .strip_prefix('=')
        .filter(|rest| !rest.is_empty())
}

fn resolve_under(base: &str, value: &str) -> String {
    if Path::new(value).is_absolute() {
        value.to_owned()
    } else {
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            value.trim_start_matches('/')
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_t3_antigravity_and_default_conversations_dirs() {
        let t3_args = [
            "/usr/local/bin/agy",
            "acp",
            "--gemini-dir",
            "/home/agent/.t3/userdata/providers/antigravity/abc",
            "--app-data-dir",
            "antigravity-acp",
        ]
        .map(str::to_owned);
        assert_eq!(
            conversations_dir(&t3_args, "/home/agent"),
            "/home/agent/.t3/userdata/providers/antigravity/abc/antigravity-acp/conversations/"
        );
        let default_args = ["/usr/local/bin/agy", "acp"].map(str::to_owned);
        assert_eq!(
            conversations_dir(&default_args, "/home/agent"),
            "/home/agent/.gemini/antigravity-cli/conversations/"
        );
    }

    #[test]
    fn extracts_only_direct_uuid_db_paths() {
        let dir = "/home/agent/.gemini/antigravity-acp/conversations/";
        let id = Uuid::new_v4();
        assert_eq!(
            conversation_from_path(&format!("{dir}{id}.db"), dir),
            Some(id)
        );
        assert_eq!(
            conversation_from_path(&format!("{dir}{id}.db-wal"), dir),
            None
        );
        assert_eq!(
            conversation_from_path(&format!("{dir}{id}.db (deleted)"), dir),
            None
        );
        assert_eq!(
            conversation_from_path(&format!("{dir}sub/{id}.db"), dir),
            None
        );
        assert_eq!(conversation_from_path(&format!("{dir}other.db"), dir), None);
    }
}
