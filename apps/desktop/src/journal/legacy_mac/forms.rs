use super::{Drafts, Target};
use anyhow::{Context, Result, ensure};
use checklist_wire::json_input::decode_unique;
use serde_json::{Value, json};

pub(super) fn project(target: &Target, bytes: &[u8], drafts: &mut Drafts) -> Result<()> {
    let Some(project) = &target.project else {
        return Ok(());
    };
    if let Some(id) = target.form.strip_prefix("ticket-edit:") {
        return edit(project, id, decode_unique(bytes)?, drafts);
    }
    let alias = |field: Value| json!(["swift-form", project, target.form, field]).to_string();
    if target.form.starts_with("request:") {
        return request(bytes, drafts, alias);
    } else if target.form.starts_with("strip-note:task:")
        || target.form.starts_with("detail-triage-note:")
    {
        let note: Value = decode_unique(bytes)?;
        if note["pendingDestination"].is_null() && empty(&note["attachments"]) {
            let body = note["body"].as_str().context("invalid note")?;
            drafts.entry(alias(json!("body"))).or_insert(body.into());
        }
    }
    Ok(())
}

fn request(bytes: &[u8], drafts: &mut Drafts, alias: impl Fn(Value) -> String) -> Result<()> {
    let record: Value = decode_unique(bytes)?;
    if !empty(&record["history"]["alternatives"]) || !empty(&record["history"]["beside"]) {
        return Ok(());
    }
    for (id, text) in answers(&record["text"])? {
        drafts.entry(alias(json!(id))).or_insert(text);
    }
    if let Some(text) = record["explanation"].as_str() {
        drafts.entry(alias(Value::Null)).or_insert(text.into());
    }
    Ok(())
}

fn empty(value: &Value) -> bool {
    value.is_null()
        || value.as_array().is_some_and(Vec::is_empty)
        || value.as_object().is_some_and(|o| o.is_empty())
}

fn answers(value: &Value) -> Result<Drafts> {
    if value.is_object() {
        return Ok(serde_json::from_value(value.clone())?);
    }
    let pairs = value.as_array().context("invalid answer map")?;
    let (pairs, rest) = pairs.as_chunks::<2>();
    ensure!(rest.is_empty(), "missing answer");
    let mut fields = Drafts::new();
    for pair in pairs {
        let key = pair[0].as_str().context("invalid answer key")?;
        let text = pair[1].as_str().context("invalid answer")?;
        ensure!(
            fields.insert(key.into(), text.into()).is_none(),
            "duplicate answer"
        );
    }
    Ok(fields)
}

fn edit(project: &str, id: &str, value: Value, drafts: &mut Drafts) -> Result<()> {
    let revision = &value["revision"];
    let version = revision["version"]
        .as_i64()
        .context("invalid edit version")?;
    ensure!(
        version > 0 && revision["project"] == project && revision["task"] == id,
        "invalid edit scope"
    );
    let scope = json!([project, id]).to_string();
    for name in ["title", "brief"] {
        let original = value["original"][name]
            .as_str()
            .context("missing original")?;
        let text = value["content"][name].as_str().context("missing edit")?;
        if original != text {
            let key = json!(["ticket-edit", scope, version.to_string(), name]).to_string();
            drafts
                .entry(key)
                .or_insert(json!({"original":original,"value":text}).to_string());
        }
    }
    Ok(())
}
