use super::*;

pub(in crate::communication) fn form_identity(form: &Value) -> Result<String, Fault> {
    Ok(Digest::canonical(form)?.to_string())
}

pub(in crate::communication) fn entry_array<'a>(
    value: &'a Value,
    key: &str,
    id_key: &str,
    limit: usize,
) -> Result<Vec<&'a Value>, Fault> {
    match value.get(key) {
        None => Ok(Vec::new()),
        Some(items) => {
            let items = items
                .as_array()
                .filter(|items| items.len() <= limit)
                .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
            let mut seen = BTreeSet::new();
            for item in items {
                if !seen.insert(required_id(item, id_key)?) {
                    return Err(Fault::code("INVALID_INPUT"));
                }
            }
            Ok(items.iter().collect())
        }
    }
}

pub(in crate::communication) fn build_form(mut form: Value, patch: &Value) -> Result<Value, Fault> {
    for key in FORM_FIELDS {
        if let Some(value) = patch.get(key) {
            patch_field(&mut form, key, value);
        }
    }
    required_text(&form, "title", 4000)?;
    optional_text(&form, "explanation", 16000)?;
    flag(&form, "blocking", true)?;
    if let Some(command) = form.get("command") {
        validate_instruction(command)?;
    }
    let questions = entry_array(&form, "questions", "id", 30)?;
    let files = entry_array(&form, "file_requests", "id", 30)?;
    if questions.is_empty() && files.is_empty() {
        return Err(Fault::code("INVALID_INPUT"));
    }
    for question in questions {
        required_text(question, "prompt", 4000)?;
        let kind = optional_text(question, "type", 32)?.unwrap_or("text");
        if !matches!(kind, "text" | "choice" | "approval" | "check") {
            return Err(Fault::code("INVALID_INPUT"));
        }
        flag(question, "required", true)?;
        flag(question, "multiple", false)?;
        let custom = flag(question, "allow_custom", false)?;
        if kind == "choice" {
            let options = entry_array(question, "options", "id", 100)?;
            if options.is_empty() && !custom {
                return Err(Fault::code("INVALID_INPUT"));
            }
            for option in options {
                required_text(option, "label", 4000)?;
            }
        }
        if let Some(command) = question.get("command") {
            validate_instruction(command)?;
        }
    }
    for file in files {
        required_text(file, "prompt", 4000)?;
        flag(file, "required", true)?;
        flag(file, "multiple", false)?;
        flag(file, "optional_explanation", false)?;
        let kind = optional_text(file, "kind", 32)?
            .or(optional_text(file, "selection", 32)?)
            .unwrap_or("either");
        if !matches!(kind, "file" | "directory" | "either") {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    Ok(form)
}

fn validate_instruction(command: &Value) -> Result<(), Fault> {
    required_text(command, "text", 16000)?;
    for field in ["working_directory", "expected_result", "label"] {
        optional_text(command, field, 4000)?;
    }
    Ok(())
}

pub(in crate::communication) fn normalize(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(in crate::communication) async fn covered_answers(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    form: &Value,
    args: &Value,
) -> Result<Value, Fault> {
    let current = entry_array(form, "questions", "id", 30)?;
    let texts: BTreeSet<_> = std::iter::once(normalize(&form["title"]))
        .chain(current.iter().map(|q| normalize(&q["prompt"])))
        .collect();
    let approval = current.iter().any(|q| q["type"] == "approval");
    const CHUNK: usize = 128;
    let mut matches = Vec::new();
    let mut after: Option<(time::OffsetDateTime, String)> = None;
    loop {
        let page: Vec<PriorAnswer> = sqlx::query_as(PRIOR_ANSWERS)
            .bind(project)
            .bind(after.as_ref().map(|(created, _)| *created))
            .bind(after.as_ref().map(|(_, id)| id))
            .bind(CHUNK as i64)
            .fetch_all(&mut *db)
            .await?;
        let more = page.len() == CHUNK;
        for row in page {
            after = Some((row.created_at, row.id.clone()));
            if let Some(found) = matching_answer(task, &texts, approval, row) {
                matches.push(found);
            }
        }
        if !more {
            break;
        }
    }
    if args.get("supersedes_answer_id").is_some() || args.get("supersede_reason").is_some() {
        let id = required_id(args, "supersedes_answer_id")?;
        let reason = required_text(args, "supersede_reason", 4000)?;
        if !matches
            .iter()
            .any(|m| m["request_id"] == id || m["answer_id"] == id)
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        return Ok(json!({"supersedes_answer_id":id,"supersede_reason":reason}));
    }
    if matches.is_empty() {
        Ok(json!({}))
    } else {
        Err(Fault::Rule(
            "COVERED_BY_EARLIER_ANSWER",
            json!({"matches":matches}),
        ))
    }
}

pub(in crate::communication) fn answer_text<'a>(
    entry: &'a Value,
    keys: &[&str],
    limit: usize,
) -> Result<&'a str, Fault> {
    for key in keys {
        if let Some(value) = optional_text(entry, key, limit)? {
            return Ok(value);
        }
    }
    Ok("")
}

pub(in crate::communication) fn validated_answers(
    form: &Value,
    args: &Value,
    complete: bool,
) -> Result<Vec<Value>, Fault> {
    let input = entry_array(args, "answers", "question_id", 30)?;
    let by_id: BTreeMap<_, _> = input
        .iter()
        .map(|item| (item["question_id"].as_str().unwrap(), *item))
        .collect();
    let questions = entry_array(form, "questions", "id", 30)?;
    if by_id
        .keys()
        .any(|id| !questions.iter().any(|q| q["id"] == *id))
    {
        return Err(Fault::code("REQUEST_CHANGED"));
    }
    let mut result = Vec::new();
    for q in questions {
        let qid = q["id"].as_str().unwrap();
        let Some(answer) = by_id.get(qid) else {
            if complete && flag(q, "required", true)? {
                return Err(incomplete(qid));
            }
            continue;
        };
        let normalized = normalized_answer(qid, q, args, answer, complete)?;
        result.push(normalized);
    }
    Ok(result)
}

fn patch_field(form: &mut Value, key: &str, value: &Value) {
    if key == "target_attachment_id" && (value.is_null() || value == "") {
        if let Some(form) = form.as_object_mut() {
            form.remove(key);
        }
    } else {
        form[key] = value.clone();
    }
}
#[derive(sqlx::FromRow)]
struct PriorAnswer {
    request: String,
    id: String,
    task: Option<String>,
    created_at: time::OffsetDateTime,
    form: Option<Value>,
    answers: Option<Value>,
}

fn matching_answer(
    task: &str,
    texts: &BTreeSet<String>,
    approval: bool,
    row: PriorAnswer,
) -> Option<Value> {
    let PriorAnswer {
        request,
        id,
        task: old_task,
        form: old,
        answers,
        ..
    } = row;
    let (Some(old), Some(Value::Array(answers))) = (old, answers) else {
        return None;
    };
    let title = texts.contains(&normalize(&old["title"]));
    let questions = old["questions"].as_array()?;
    let matching: Vec<_> = questions
        .iter()
        .filter(|q| {
            let answered = answers
                .iter()
                .any(|a| a["question_id"] == q["id"] && a["result"] != "not_checked");
            answered
                && (title
                    || texts.contains(&normalize(&q["prompt"]))
                    || (approval && q["type"] == "approval" && old_task.as_deref() == Some(task)))
        })
        .collect();
    if !matching.is_empty() {
        Some(
            json!({"request_id":request,"answer_id":id,"task_id":old_task,"title":old["title"],
                    "matching_question_text":matching.iter().filter_map(|q|q["prompt"].as_str()).collect::<Vec<_>>().join("; "),
                    "answers":answers.iter().filter(|a|matching.iter().any(|q|q["id"]==a["question_id"])).collect::<Vec<_>>()}),
        )
    } else {
        None
    }
}
fn incomplete(qid: &str) -> Fault {
    Fault::Rule("ANSWER_INCOMPLETE", json!({"question_id":qid}))
}
fn normalized_answer(
    qid: &str,
    q: &Value,
    args: &Value,
    answer: &Value,
    complete: bool,
) -> Result<Value, Fault> {
    let kind = q["type"].as_str().unwrap_or("text");
    if let Some(claimed) = answer.get("type")
        && claimed != kind
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let allowed: &[&str] = match kind {
        "text" => &["question_id", "type", "text", "value"],
        "choice" => &["question_id", "type", "option_ids", "value", "custom_text"],
        _ => &["question_id", "type", "result", "value"],
    };
    if !answer
        .as_object()
        .is_some_and(|a| a.keys().all(|k| allowed.contains(&k.as_str())))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let normalized = match kind {
        "text" => {
            let text = answer_text(answer, &["text", "value"], 16000)?;
            if text.trim().is_empty() {
                return Err(incomplete(qid));
            }
            json!({"question_id":qid,"text":text})
        }
        "choice" => choice_answer(qid, q, answer)?,
        _ => {
            let state = answer_text(answer, &["result", "value"], 100)?;
            let allowed = if kind == "approval" {
                ["approved", "changes_requested", "declined", "not_checked"]
            } else {
                ["passed", "failed", "declined", "not_checked"]
            };
            if !allowed.contains(&state)
                || complete
                    && state == "not_checked"
                    && answer_text(args, &["explanation"], 16000)?
                        .trim()
                        .is_empty()
            {
                return Err(incomplete(qid));
            }
            json!({"question_id":qid,"result":state})
        }
    };
    Ok(normalized)
}
fn choice_answer(qid: &str, q: &Value, answer: &Value) -> Result<Value, Fault> {
    let value = answer_text(answer, &["value"], 4000)?;
    let custom = answer_text(answer, &["custom_text"], 16000)?;
    let options = entry_array(q, "options", "id", 100)?;
    let choices: Vec<&str> = match answer.get("option_ids") {
        Some(ids) => ids
            .as_array()
            .and_then(|ids| ids.iter().map(Value::as_str).collect())
            .ok_or_else(|| Fault::code("INVALID_INPUT"))?,
        None if !value.is_empty() => vec![value],
        None => Vec::new(),
    };
    let custom_present = !custom.trim().is_empty();
    if choices.iter().collect::<BTreeSet<_>>().len() != choices.len()
        || !choices
            .iter()
            .all(|id| options.iter().any(|q| q["id"] == *id))
        || choices.len() + usize::from(custom_present)
            > if flag(q, "multiple", false)? { 100 } else { 1 }
        || choices.is_empty() && !custom_present
        || !custom.is_empty() && (!flag(q, "allow_custom", false)? || !custom_present)
    {
        return Err(incomplete(qid));
    }
    Ok(json!({"question_id":qid,"option_ids":choices,"custom_text":custom}))
}
const PRIOR_ANSWERS: &str = "WITH page AS MATERIALIZED (
               SELECT rr.request_id,rr.id,rr.created_at,rr.form_revision,rr.payload->'answers' AS answers
               FROM checklist.request_responses rr
               WHERE rr.project_id=$1 AND rr.origin IN ('owner_verified','legacy_human')
                 AND rr.payload->>'action' IN ('send','answered')
                 AND ($2::timestamptz IS NULL OR (rr.created_at,rr.id)>($2,$3))
               ORDER BY rr.created_at,rr.id LIMIT $4
             )
             SELECT rr.request_id::text AS request,rr.id::text,r.task_id::text AS task,rr.created_at,
                CASE WHEN rr.form_revision=r.form_revision THEN
                  jsonb_build_object('title',r.form->'title','questions',r.form->'questions')
                ELSE history.form END AS form,rr.answers
             FROM page rr JOIN checklist.human_requests r ON r.project_id=$1 AND r.id=rr.request_id
             LEFT JOIN LATERAL (
               SELECT jsonb_build_object('title',historical.value->'title','questions',historical.value->'questions') AS form
               FROM jsonb_array_elements(CASE
                 WHEN jsonb_typeof(r.details->'form_history')='array' THEN r.details->'form_history'
                 ELSE '[]'::jsonb END) AS historical(value)
               WHERE rr.form_revision<>r.form_revision
                 AND historical.value->'form_revision'=to_jsonb(rr.form_revision::bigint)
               LIMIT 1
             ) history ON true ORDER BY rr.created_at,rr.id";
