//! Shared enrichment and verbatim formatting for Human Request answers and agent reads (CL-709).

use serde_json::{Map, Value, json};

pub(super) struct ContinuationInput<'a> {
    pub(super) ticket_key: &'a str,
    pub(super) request_id: &'a str,
    pub(super) form_revision: i64,
    pub(super) form: &'a Value,
    pub(super) response_id: &'a str,
    pub(super) action: &'a str,
    pub(super) complete: bool,
    pub(super) partial: bool,
    pub(super) explanation: &'a str,
    pub(super) answers: &'a [Value],
    pub(super) files: &'a [Value],
}

/// Build the continuation note body and structured `details` for a verified
/// Human Request response, preserving all chosen options and owner-written text verbatim.
pub(super) fn continuation_payload(input: &ContinuationInput<'_>) -> (String, Value) {
    let answers: Vec<Value> = input
        .answers
        .iter()
        .map(|a| enrich_answer(Some(input.form), a))
        .collect();
    let files: Vec<Value> = input
        .files
        .iter()
        .map(|f| enrich_file(Some(input.form), f))
        .collect();
    let human_response = json!({
        "request_id": input.request_id, "response_id": input.response_id,
        "form_revision": input.form_revision, "title": input.form["title"],
        "action": input.action, "complete": input.complete, "partial": input.partial,
        "explanation": input.explanation, "answers": answers, "files": files,
    });
    let body = render_body(input, &human_response);
    let details = json!({
        "human_request_id": input.request_id, "human_response_id": input.response_id,
        "form_revision": input.form_revision, "human_response": human_response,
    });
    (body, details)
}

/// Strip owner-only fields and attach resolved question prompts, options, and
/// selected option labels to every response for agent callers.
pub fn prepare_agent_request_view(detail: &mut Value) {
    if let Some(fields) = detail.as_object_mut() {
        fields.remove("owner_actions");
        fields.remove("owner_snoozed");
    }
    let current_rev = detail["form_revision"].as_i64();
    let current_form =
        json!({"questions": detail["questions"], "file_requests": detail["file_requests"]});
    let history = detail["form_history"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let Some(responses) = detail.get_mut("responses").and_then(Value::as_array_mut) else {
        return;
    };
    for response in responses {
        let form = form_for_revision(
            response["form_revision"].as_i64(),
            current_rev,
            &current_form,
            &history,
        );
        enrich_response(form, response);
    }
}

fn form_for_revision<'a>(
    response_rev: Option<i64>,
    current_rev: Option<i64>,
    current_form: &'a Value,
    history: &'a [Value],
) -> Option<&'a Value> {
    if response_rev.is_some() && response_rev == current_rev {
        return Some(current_form);
    }
    let rev = response_rev?;
    history
        .iter()
        .rev()
        .find(|e| e["form_revision"].as_i64() == Some(rev))
}

fn enrich_response(form: Option<&Value>, response: &mut Value) {
    for (key, enrich) in [
        (
            "answers",
            enrich_answer as fn(Option<&Value>, &Value) -> Value,
        ),
        ("files", enrich_file as fn(Option<&Value>, &Value) -> Value),
    ] {
        if let Some(items) = response.get_mut(key).and_then(Value::as_array_mut) {
            items.iter_mut().for_each(|item| *item = enrich(form, item));
        }
    }
}

fn enrich_answer(form: Option<&Value>, answer: &Value) -> Value {
    let mut out = answer.clone();
    let Some(fields) = out.as_object_mut() else {
        return out;
    };
    let qid = answer["question_id"].as_str().unwrap_or_default();
    let question = find_entry(form, "questions", "id", qid);
    let kind = question
        .and_then(|q| q["type"].as_str())
        .or_else(|| answer["type"].as_str())
        .unwrap_or_else(|| infer_answer_kind(answer));
    if let Some(prompt) = question.and_then(|q| q.get("prompt")) {
        fields.insert("prompt".into(), prompt.clone());
    }
    fields.insert("type".into(), json!(kind));
    if kind == "choice" || answer.get("option_ids").is_some() {
        enrich_choice_fields(fields, question, answer);
    }
    out
}

fn infer_answer_kind(answer: &Value) -> &'static str {
    if answer.get("option_ids").is_some() || answer.get("custom_text").is_some() {
        "choice"
    } else if answer.get("result").is_some() {
        "check"
    } else {
        "text"
    }
}

fn enrich_choice_fields(fields: &mut Map<String, Value>, question: Option<&Value>, answer: &Value) {
    let options = question
        .and_then(|q| q["options"].as_array())
        .map(Vec::as_slice);
    if let Some(opts) = options {
        fields.insert("options".into(), Value::Array(opts.to_vec()));
    }
    let selected: Vec<Value> = answer["option_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|id| selected_option(id, options))
        .collect();
    fields.insert("selected_options".into(), Value::Array(selected));
}

fn selected_option(id: &str, options: Option<&[Value]>) -> Value {
    let label = options
        .into_iter()
        .flatten()
        .find(|opt| opt["id"].as_str() == Some(id))
        .and_then(|opt| opt["label"].as_str())
        .unwrap_or(id);
    json!({"id": id, "label": label})
}

fn enrich_file(form: Option<&Value>, file: &Value) -> Value {
    let mut out = file.clone();
    let Some(fields) = out.as_object_mut() else {
        return out;
    };
    let fid = file["file_request_id"].as_str().unwrap_or_default();
    if let Some(prompt) =
        find_entry(form, "file_requests", "id", fid).and_then(|spec| spec.get("prompt"))
    {
        fields.insert("prompt".into(), prompt.clone());
    }
    out
}

fn find_entry<'a>(
    form: Option<&'a Value>,
    list_key: &str,
    id_key: &str,
    id: &str,
) -> Option<&'a Value> {
    form?
        .get(list_key)?
        .as_array()?
        .iter()
        .find(|entry| entry[id_key].as_str() == Some(id))
}

fn render_body(input: &ContinuationInput<'_>, human_response: &Value) -> String {
    let mut lines = vec![format!(
        "Ticket metadata: {}. Human response saved for form {}: {}.",
        input.ticket_key, input.form_revision, input.action
    )];
    if input.partial {
        lines.push("Status: partial".into());
    }
    if let Some(title) = human_response["title"].as_str().filter(|t| !t.is_empty()) {
        lines.push(format!("Request: {title}"));
    }
    for answer in human_response["answers"].as_array().into_iter().flatten() {
        append_answer_lines(&mut lines, answer);
    }
    for file in human_response["files"].as_array().into_iter().flatten() {
        append_file_lines(&mut lines, file);
    }
    if !input.explanation.is_empty() {
        lines.push(format!("Explanation: {}", input.explanation));
    }
    lines.join("\n")
}

fn append_answer_lines(lines: &mut Vec<String>, answer: &Value) {
    push_prompt_heading(
        lines,
        answer["prompt"].as_str(),
        answer["question_id"].as_str(),
    );
    let selected = format_selected_options(answer);
    if !selected.is_empty() {
        lines.push(format!("  Selected: {selected}"));
    }
    for (field, label) in [
        ("custom_text", "Custom answer"),
        ("text", "Answer"),
        ("result", "Result"),
    ] {
        if let Some(val) = answer[field].as_str().filter(|v| !v.is_empty()) {
            lines.push(format!("  {label}: {val}"));
        }
    }
}

fn push_prompt_heading(lines: &mut Vec<String>, prompt: Option<&str>, id: Option<&str>) {
    let id = id.unwrap_or_default();
    match prompt.filter(|p| !p.is_empty()) {
        Some(prompt) => lines.push(format!("- {prompt} ({id}):")),
        None => lines.push(format!("- {id}:")),
    }
}

fn format_selected_options(answer: &Value) -> String {
    answer["selected_options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|opt| {
            let id = opt["id"].as_str()?;
            let label = opt["label"].as_str().unwrap_or(id);
            Some(if label == id {
                id.to_owned()
            } else {
                format!("{label} ({id})")
            })
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn append_file_lines(lines: &mut Vec<String>, file: &Value) {
    push_prompt_heading(
        lines,
        file["prompt"].as_str(),
        file["file_request_id"].as_str(),
    );
    let count = file["object_refs"]
        .as_array()
        .or_else(|| file["reference_refs"].as_array())
        .map_or(0, Vec::len);
    lines.push(format!("  Files: {count} selected"));
    if let Some(explanation) = file["explanation"].as_str().filter(|e| !e.is_empty()) {
        lines.push(format!("  Explanation: {explanation}"));
    }
}

#[cfg(test)]
#[path = "answer_content_tests.rs"]
mod tests;
