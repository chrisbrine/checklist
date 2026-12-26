use super::*;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub(super) fn fields(form: &Value, more: bool) -> Vec<Value> {
    array(&form["questions"])
        .iter()
        .map(|q| field(q, more, q["type"].as_str().unwrap_or("text")))
        .chain(array(&form["file_requests"]).iter().map(|f| {
            field(
                f,
                more,
                f["kind"]
                    .as_str()
                    .or(f["selection"].as_str())
                    .unwrap_or("either"),
            )
        }))
        .collect()
}

fn field(form: &Value, more: bool, kind: &str) -> Value {
    let options: Vec<_> = array(&form["options"])
        .iter()
        .map(|v| json!({"id":v["id"],"label":v["label"]}))
        .collect();
    let mut row = json!({"id":form["id"],"label":form["prompt"],"kind":kind,
        "required":form["required"].as_bool().unwrap_or(true),
        "multiple":form["multiple"].as_bool().unwrap_or(false),
        "allow_custom":form["allow_custom"].as_bool().unwrap_or(false),"options":options});
    if more {
        row["command"] = command(form);
        row["explains_file"] = json!(form["optional_explanation"] == true);
    }
    row
}

pub(super) fn command(form: &Value) -> Value {
    let c = &form["command"];
    let Some(text) = c["text"].as_str() else {
        return Value::Null;
    };
    json!({"text":text,"expected":c["expected_result"].as_str(),"reason":c["reason"].as_str(),
        "has_folder":c["working_directory"].as_str().is_some_and(|v|!v.is_empty())})
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn canonical_uuid(raw: &str) -> Option<&str> {
    Uuid::parse_str(raw)
        .ok()
        .filter(|parsed| parsed.to_string() == raw)
        .map(|_| raw)
}

pub(super) type Stored = (String, String, String, String, Value);

pub(super) async fn answers(db: &mut PgConnection, p: &str, r: &str) -> Result<Vec<Value>, Error> {
    let selected: Vec<Stored> = sqlx::query_as(
        "SELECT id::text,origin,form_revision::text,created_at::text,payload FROM checklist.request_responses
         WHERE project_id=$1 AND request_id=$2 AND origin IN ('owner_verified','legacy_human')
         ORDER BY created_at DESC,id LIMIT 10001")
        .bind(p).bind(r).fetch_all(&mut *db).await?;
    if selected.len() > 10000 {
        return Err(Error::ResultTooLarge);
    }
    project(db, p, selected, false).await
}

pub(super) async fn project(
    db: &mut PgConnection,
    p: &str,
    selected: Vec<Stored>,
    more: bool,
) -> Result<Vec<Value>, Error> {
    let metadata = load_file_metadata(db, p, &selected, more).await?;
    let mut rows = Vec::with_capacity(selected.len());
    for (id, origin, revision, created, payload) in selected {
        let mut values = answers_text(&payload, more);
        for file in array(&payload["files"]) {
            let files = resolve_files(file, &metadata);
            values.push(
                json!({"field_id":file["file_request_id"],"text":file["explanation"].as_str(),
                "choice_ids":[],"files":files}),
            );
        }
        let mut row = json!({"id":id,"origin":origin,"form_revision":revision,"created_at":created,"values":values});
        if more {
            row["action"] = json!(payload["action"].as_str().unwrap_or("answered"));
            row["complete"] = json!(payload["complete"].as_bool().unwrap_or(false));
            row["explanation"] = json!(payload["explanation"].as_str());
            row["form"] = json!("not_kept");
        }
        rows.push(row);
    }
    Ok(rows)
}

fn answers_text(payload: &Value, more: bool) -> Vec<Value> {
    array(&payload["answers"]).iter().map(|answer| {
        let choices: Vec<_> = array(&answer["option_ids"]).iter().filter_map(Value::as_str).collect();
        let mut value=json!({"field_id":answer["question_id"],"text":answer["text"].as_str().or(answer["custom_text"].as_str()),
            "choice_ids":choices,"files":[]});
        if more {
            add_answer_texts(&mut value, answer);
        }
        value
    }).collect()
}

fn add_answer_texts(value: &mut Value, answer: &Value) {
    for key in ["result", "custom_text"] {
        if let Some(text) = answer[key].as_str() {
            value[key] = json!(text);
        }
    }
}

struct FileMetadata {
    objects: HashMap<String, Value>,
    attachments: HashMap<String, Value>,
}

async fn load_file_metadata(
    db: &mut PgConnection,
    project: &str,
    selected: &[Stored],
    more: bool,
) -> Result<FileMetadata, Error> {
    let mut objects = Vec::new();
    let mut refs = Vec::new();
    let mut seen_objects = HashSet::new();
    let mut seen_refs = HashSet::new();
    for (_, _, _, _, payload) in selected {
        collect_file_ids(
            payload,
            (&mut objects, &mut seen_objects),
            (&mut refs, &mut seen_refs),
        );
    }
    if objects.is_empty() && refs.is_empty() {
        return Ok(FileMetadata {
            objects: HashMap::new(),
            attachments: HashMap::new(),
        });
    }
    let rows: Vec<(String, String, Value)> = sqlx::query_as(
        "SELECT 'object',id::text,jsonb_build_object('id',id,'display_name',display_name,'size',size::text,'sha256',encode(sha256,'hex'))
         FROM checklist.objects WHERE project_id=$1 AND id=ANY($2::text[]::uuid[]) AND bucket_role='managed' AND (NOT $4 OR state='available')
         UNION ALL SELECT 'attachment',id::text,jsonb_build_object('id',id,'display_name',name,'size',size::text,'sha256',encode(sha256,'hex'))
         FROM checklist.attachments WHERE project_id=$1 AND id=ANY($3::text[]) AND NOT unlinked",
    )
    .bind(project)
    .bind(&objects)
    .bind(&refs).bind(more)
    .fetch_all(db)
    .await?;
    let mut metadata = FileMetadata {
        objects: HashMap::new(),
        attachments: HashMap::new(),
    };
    for (kind, id, row) in rows {
        if kind == "object" {
            metadata.objects.insert(id, row);
        } else {
            metadata.attachments.insert(id, row);
        }
    }
    Ok(metadata)
}

fn push_unique<'a>(
    items: &'a [Value],
    key: &str,
    normalize: fn(&str) -> Option<&str>,
    target: (&mut Vec<&'a str>, &mut HashSet<&'a str>),
) {
    for id in items
        .iter()
        .filter_map(|item| item[key].as_str().and_then(normalize))
    {
        if target.1.insert(id) {
            target.0.push(id);
        }
    }
}

fn collect_file_ids<'a>(
    payload: &'a Value,
    objects: (&mut Vec<&'a str>, &mut HashSet<&'a str>),
    refs: (&mut Vec<&'a str>, &mut HashSet<&'a str>),
) {
    for file in array(&payload["files"]) {
        push_unique(
            array(&file["object_refs"]),
            "object_id",
            canonical_uuid,
            (objects.0, objects.1),
        );
        push_unique(
            array(&file["reference_refs"]),
            "attachment_id",
            |raw| Some(raw),
            (refs.0, refs.1),
        );
    }
}

fn collect_resolved(
    items: &[Value],
    key: &str,
    normalize: fn(&str) -> Option<&str>,
    lookup: &HashMap<String, Value>,
    files: &mut Vec<Value>,
) {
    let mut seen = HashSet::new();
    for id in items
        .iter()
        .filter_map(|item| item[key].as_str().and_then(normalize))
    {
        if seen.insert(id)
            && let Some(row) = lookup.get(id)
        {
            files.push(row.clone());
        }
    }
}

fn resolve_files(file: &Value, metadata: &FileMetadata) -> Vec<Value> {
    let mut files = Vec::new();
    collect_resolved(
        array(&file["object_refs"]),
        "object_id",
        canonical_uuid,
        &metadata.objects,
        &mut files,
    );
    collect_resolved(
        array(&file["reference_refs"]),
        "attachment_id",
        |raw| Some(raw),
        &metadata.attachments,
        &mut files,
    );
    files
}
