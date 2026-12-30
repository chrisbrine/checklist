use crate::state::State;
use anyhow::{Context, Result, ensure};
use checklist_desktop_core::BridgeReply;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default, Serialize, Deserialize)]
struct Field {
    revision: u64,
    text: Option<String>,
    alternatives: BTreeMap<String, String>,
    generation: u64,
}

type Fields = BTreeMap<String, Field>;

#[derive(Deserialize)]
#[serde(untagged)]
enum Stored {
    Current(Fields),
    Legacy(BTreeMap<String, String>),
}

fn load(state: &State) -> Result<Fields> {
    Ok(match state.load("drafts")? {
        None => Fields::new(),
        Some(Stored::Current(fields)) => fields,
        Some(Stored::Legacy(old)) => old
            .into_iter()
            .map(|(key, text)| {
                (
                    key,
                    Field {
                        revision: 1,
                        text: Some(text),
                        ..Default::default()
                    },
                )
            })
            .collect(),
    })
}

impl Field {
    fn respond(&self, reply: &mut BridgeReply) {
        reply
            .data
            .insert("draftVersion".into(), json!(self.revision.to_string()));
        reply
            .data
            .insert("generation".into(), json!(self.generation.to_string()));
        reply.data.insert("text".into(), json!(self.text));
        reply
            .data
            .insert("alternatives".into(), json!(self.alternatives));
    }

    fn conflicted(&mut self, clear: bool, text: &str, reply: &mut BridgeReply) -> Result<()> {
        // Keep the last non-empty local alternative even across a stale
        // Backspace. Never advance a losing writer to the winner's version.
        if !clear && !text.is_empty() {
            self.alternatives.insert(reply.view.clone(), text.into());
            self.generation = self
                .generation
                .checked_add(1)
                .context("draft conflict limit")?;
        }
        reply.data.insert("conflict".into(), json!(true));
        Ok(())
    }

    // Return whether the caller should persist the field.
    fn update(&mut self, change: &Value, reply: &mut BridgeReply) -> Result<bool> {
        let text = change["text"].as_str().context("invalid draft")?;
        let version = change["draftVersion"]
            .as_str()
            .context("missing draft version")?;
        let resolving = change["resolve"].as_str();
        let clear = change["clear"] == true;
        if version != self.revision.to_string()
            || resolving.is_some_and(|g| g != self.generation.to_string())
            || (clear && self.text.as_deref() != Some(text))
        {
            // A rejected choice is never a new edit from this view. It may
            // refer to an alternative already superseded by the next input.
            if resolving.is_some() {
                reply.data.insert("conflict".into(), json!(true));
                self.respond(reply);
                return Ok(false);
            }
            self.conflicted(clear, text, reply)?;
            self.respond(reply);
            return Ok(true);
        }
        if resolving.is_some() {
            self.alternatives.clear();
        }
        self.text = (!clear && !text.is_empty()).then(|| text.to_owned());
        self.revision = self
            .revision
            .checked_add(1)
            .context("draft version limit")?;
        self.respond(reply);
        Ok(true)
    }
}

// IPC is serialized on the UI thread. Persist text, tombstones and revisions
// together in one authenticated atomic replacement, including conflict copies.
pub(crate) fn draft(state: &State, raw: &str, reply: &mut BridgeReply) -> Result<()> {
    let change: Value = serde_json::from_str(raw)?;
    let key = change["key"].as_str().context("missing field")?;
    ensure!(key.len() <= 2048, "invalid field");
    let mut drafts = load(state)?;
    if change["text"].is_null() {
        resolve(state, &mut drafts, key, &change["alias"])?;
        drafts.get(key).unwrap_or(&Field::default()).respond(reply);
        return Ok(());
    }
    if !drafts
        .entry(key.into())
        .or_default()
        .update(&change, reply)?
    {
        return Ok(());
    }
    let live = drafts
        .values()
        .filter(|v| v.text.is_some() || !v.alternatives.is_empty())
        .count();
    ensure!(live <= 512, "too many drafts");
    state.store("drafts", &drafts)
}

// Keep a single in-progress capture per view. No part becomes durable until the
// last one arrives. Losing a view mid-write preserves the last complete draft.
#[derive(Default)]
pub(crate) struct Buffer {
    data: zeroize::Zeroizing<String>,
    next: usize,
    expected: Option<(String, bool)>,
}

impl Buffer {
    pub fn push(&mut self, state: &State, raw: &str, reply: &mut BridgeReply) -> Result<()> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Part {
            index: usize,
            #[serde(rename = "draftVersion")]
            version: String,
            text: String,
            last: bool,
            clear: bool,
        }
        let part: Part = serde_json::from_str(raw)?;
        if part.index == 0 {
            *self = Self::default();
            self.expected = Some((part.version.clone(), part.clear));
        }
        ensure!(
            self.expected.as_ref() == Some(&(part.version.clone(), part.clear)),
            "changed draft part"
        );
        ensure!(self.next == part.index && self.next < 256, "wrong part");
        ensure!(
            self.data.len() + part.text.len() <= 512 * 1024,
            "draft too long"
        );
        self.data.push_str(&part.text);
        self.next += 1;
        if part.last {
            let text = std::mem::take(self).data;
            let change = json!({"key":r#"["capture","floating","1","form"]"#,"text":text.as_str(),"clear":part.clear,"draftVersion":part.version});
            draft(state, &change.to_string(), reply)?;
        }
        Ok(())
    }
}

// Resolve once. The Swift name is a digest, so the live form supplies its
// exact scope on first focus. Discard the alias even if a newer edit wins.
fn resolve(state: &State, drafts: &mut Fields, key: &str, alias: &Value) -> Result<()> {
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
