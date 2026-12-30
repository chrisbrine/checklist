use crate::state::State;
use anyhow::{Context, Result, ensure};
use checklist_desktop_core::BridgeReply;
use serde_json::{Value, json};
use std::collections::BTreeMap;
pub(crate) fn draft(state: &State, raw: &str, reply: &mut BridgeReply) -> Result<()> {
    let change: Value = serde_json::from_str(raw)?;
    let key = change["key"].as_str().context("missing field")?;
    ensure!(key.len() <= 2048, "invalid field");
    let mut drafts: BTreeMap<String, String> = state.load("drafts")?.unwrap_or_default();
    match &change["text"] {
        Value::Null => {
            resolve(state, &mut drafts, key, &change["alias"])?;
            reply.data.insert("text".into(), json!(drafts.get(key)));
            return Ok(());
        }
        Value::String(s) if change["clear"] == true => {
            if drafts.get(key) != Some(s) {
                return Ok(());
            }
            drafts.remove(key);
        }
        Value::String(s) if s.is_empty() => {
            drafts.remove(key);
        }
        Value::String(s) => {
            drafts.insert(key.into(), s.clone());
        }
        _ => anyhow::bail!("invalid draft"),
    }
    ensure!(drafts.len() <= 512, "too many drafts");
    state.store("drafts", &drafts)
}

// Keep a single in-progress capture per view. No part becomes durable until the
// last one arrives. Losing a view mid-write preserves the last complete draft.
#[derive(Default)]
pub(crate) struct Buffer {
    data: zeroize::Zeroizing<String>,
    next: usize,
}

impl Buffer {
    pub fn push(&mut self, state: &State, raw: &str, reply: &mut BridgeReply) -> Result<()> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Part {
            index: usize,
            text: String,
            last: bool,
            clear: bool,
        }
        let part: Part = serde_json::from_str(raw)?;
        if part.index == 0 {
            *self = Self::default();
        }
        ensure!(self.next == part.index && self.next < 256, "wrong part");
        ensure!(
            self.data.len() + part.text.len() <= 512 * 1024,
            "draft too long"
        );
        self.data.push_str(&part.text);
        self.next += 1;
        if part.last {
            let text = std::mem::take(self).data;
            let change = json!({"key":r#"["capture","floating","1","form"]"#,"text":text.as_str(),"clear":part.clear});
            draft(state, &change.to_string(), reply)?;
        }
        Ok(())
    }
}

// Resolve once. The Swift name is a digest, so the live form supplies its
// exact scope on first focus. Discard the alias even if a newer edit wins.
fn resolve(
    state: &State,
    drafts: &mut BTreeMap<String, String>,
    key: &str,
    alias: &Value,
) -> Result<()> {
    if alias.is_null() {
        return Ok(());
    }
    let [form, field]: [Value; 2] = serde_json::from_value(alias.clone())?;
    let [scope, id, _, name]: [String; 4] = serde_json::from_str(key)?;
    let project = if scope == "composer" {
        let target: Value =
            serde_json::from_str(id.strip_prefix("note:").context("invalid note")?)?;
        target[0].as_str().context("invalid project")?.to_owned()
    } else if field.is_null() {
        scope
            .strip_prefix("note:")
            .context("invalid explanation")?
            .to_owned()
    } else {
        ensure!(field == name, "invalid field");
        scope
    };
    let source = json!(["swift-form", project, form, field]).to_string();
    if let Some(text) = drafts.remove(&source) {
        drafts.entry(key.into()).or_insert(text);
        state.store("drafts", drafts)?;
    }
    Ok(())
}
