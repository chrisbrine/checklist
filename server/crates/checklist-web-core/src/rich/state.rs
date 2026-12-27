//! Pure form rules. The native signer validates evidence and constructs its own arguments.
use super::*;
use serde_json::{Value, json};

#[derive(Default, Deserialize)]
#[serde(default)]
struct Draft {
    text: BTreeMap<String, String>,
    selections: BTreeMap<String, Vec<String>>,
    files: BTreeMap<String, Vec<Value>>,
    explanation: String,
    inspected: Vec<String>,
}

fn short(fields: &[RequestField]) -> bool {
    let [q] = fields else { return false };
    match q.kind.as_str() {
        "approval" | "check" | "text" => true,
        "choice" => {
            !q.multiple
                && (1..=8).contains(&q.options.len())
                && q.options.iter().all(|o| o.label.chars().count() <= 60)
        }
        _ => false,
    }
}

#[derive(Default)]
struct State {
    answers: Vec<Value>,
    missing: Vec<Value>,
    note: bool,
    files: bool,
    invalid: bool,
}

impl State {
    fn missing(&mut self, id: &str, reason: &str) {
        self.missing.push(json!({"field_id":id,"reason":reason}));
    }

    fn collect(&mut self, q: &RequestField, d: &Draft) {
        if matches!(q.kind.as_str(), "file" | "either" | "directory") {
            self.collect_file(q, d);
            return;
        }
        match response(q, d) {
            Ok(Some(value)) => self.collect_value(value, q, d),
            Ok(None) if q.required => self.missing(&q.id, "answer"),
            Ok(None) => (),
            Err(()) => self.invalid = true,
        }
    }

    fn collect_file(&mut self, q: &RequestField, d: &Draft) {
        let items = d.files.get(&q.id).map_or(&[][..], Vec::as_slice);
        let n = items.len();
        self.files |= n > 0;
        let has_copy = items.iter().any(|item| has_non_null(item, "object_id"));
        let has_ref = items.iter().any(|item| has_non_null(item, "attachment_id"));
        let mixed = has_copy && has_ref;
        let bad_dir = q.kind == "directory" && has_copy;
        let both_on_one = items
            .iter()
            .any(|item| has_non_null(item, "object_id") && has_non_null(item, "attachment_id"));
        let bad_kind = items.iter().any(|item| !file_item_kind_ok(q, item));
        self.invalid |=
            n > if q.multiple { 100 } else { 1 } || mixed || bad_dir || both_on_one || bad_kind;
        if q.required && n == 0 {
            self.missing(&q.id, "file");
        }
    }
    fn collect_value(&mut self, value: Value, q: &RequestField, d: &Draft) {
        let unchecked = value["result"] == "not_checked";
        self.note |= unchecked;
        if unchecked && d.explanation.trim().is_empty() {
            self.missing(&q.id, "note");
        }
        self.answers.push(value);
    }

    fn reason(&self, action: &str, d: &Draft) -> Option<&str> {
        let empty = d.explanation.trim().is_empty();
        match action {
            "snooze" | "unsnooze" => None,
            _ if !text_valid(d.explanation.trim()) => Some("invalid"),
            "cancel" => None,
            _ if self.invalid => Some("invalid"),
            _ => self.content_reason(action, empty),
        }
    }

    fn has_no_content(&self, empty: bool) -> bool {
        self.answers.is_empty() && !self.files && empty
    }

    fn content_reason(&self, action: &str, empty: bool) -> Option<&str> {
        match action {
            "clarification" | "cannot_do" if empty => Some("note"),
            "answer" => self.missing.first()?.get("reason")?.as_str(),
            "partial" if self.note && empty => Some("note"),
            "partial" if self.has_no_content(empty) => Some("answer"),
            _ => None,
        }
    }
}

fn has_non_null(item: &Value, key: &str) -> bool {
    item.get(key).is_some_and(|value| !value.is_null())
}

fn file_item_kind_ok(q: &RequestField, item: &Value) -> bool {
    match item.get("kind") {
        None | Some(Value::Null) => true,
        Some(Value::String(kind)) if q.kind == "directory" => kind == "directory",
        Some(Value::String(kind)) => kind == "file",
        Some(_) => false,
    }
}

fn text_valid(text: &str) -> bool {
    text.len() <= 16000 && !text.contains('\0')
}

fn response(q: &RequestField, d: &Draft) -> Result<Option<Value>, ()> {
    let text = d.text.get(&q.id).map_or("", |s| s.trim());
    if !text_valid(text) {
        return Err(());
    }
    let mut ids = d.selections.get(&q.id).cloned().unwrap_or_default();
    if custom_instead(q, text) {
        ids.clear()
    }
    if text.is_empty() && ids.is_empty() {
        return Ok(None);
    }
    ids.sort();
    let mut a = json!({"question_id":q.id});
    match q.kind.as_str() {
        "text" if ids.is_empty() => a["text"] = json!(text),
        "choice" => choice(q, &ids, text, &mut a)?,
        _ if offered_result(q, &ids, text) => a["result"] = json!(ids[0]),
        _ => return Err(()),
    }
    Ok(Some(a))
}

fn choice(q: &RequestField, ids: &[String], text: &str, a: &mut Value) -> Result<(), ()> {
    let count = ids.len() + usize::from(!text.is_empty());
    if count > if q.multiple { 100 } else { 1 }
        || (!q.allow_custom && !text.is_empty())
        || !bounded_unique(ids.iter().map(String::as_str), 100)
        || ids.iter().any(|id| !q.options.iter().any(|o| o.id == *id))
    {
        return Err(());
    }
    a["option_ids"] = json!(ids);
    if !text.is_empty() {
        a["custom_text"] = json!(text)
    }
    Ok(())
}

pub(super) fn compute(item: &str, draft: &str) -> Decoded {
    if item.len() > PAGE_BYTES || draft.len() > PAGE_BYTES {
        return Err(error());
    }
    let detail: RequestDetail = json_input::decode(item.as_bytes()).map_err(|_| error())?;
    let draft: Draft = json_input::decode(draft.as_bytes()).map_err(|_| error())?;
    let mut state = State::default();
    for q in &detail.fields {
        state.collect(q, &draft)
    }
    for file in detail.files.iter().flatten() {
        if !state.note && !draft.inspected.contains(&file.attachment_id) {
            state.missing(&file.attachment_id, "look");
        }
    }
    let mut actions = json!({});
    for &action in requests::ACTIONS {
        let offered = detail
            .actions
            .as_ref()
            .is_some_and(|a| a.iter().any(|s| s == action));
        actions[action] = json!(if offered {
            state.reason(action, &draft)
        } else {
            Some("unavailable")
        });
    }
    Ok(json!({"form":if short(&detail.fields){"short"}else{"long"},
        "missing":state.missing,"answers":state.answers,"actions":actions})
    .to_string())
}

fn offered_result(q: &RequestField, ids: &[String], text: &str) -> bool {
    ids.len() == 1
        && text.is_empty()
        && requests::result(&ids[0], &q.kind)
        && (q.options.is_empty() || q.options.iter().any(|o| o.id == ids[0]))
}

fn custom_instead(q: &RequestField, text: &str) -> bool {
    q.kind == "choice" && !q.multiple && q.allow_custom && !text.is_empty()
}
