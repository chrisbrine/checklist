use super::*;

pub(super) fn fields(form: &Value) -> Vec<Value> {
    array(&form["questions"])
        .iter()
        .map(|q| field(q, q["type"].as_str().unwrap_or("text")))
        .chain(array(&form["file_requests"]).iter().map(|f| {
            field(
                f,
                f["kind"]
                    .as_str()
                    .or(f["selection"].as_str())
                    .unwrap_or("either"),
            )
        }))
        .collect()
}

fn field(form: &Value, kind: &str) -> Value {
    let options: Vec<_> = array(&form["options"])
        .iter()
        .map(|v| json!({"id":v["id"],"label":v["label"]}))
        .collect();
    json!({"id":form["id"],"label":form["prompt"],"kind":kind,
        "required":form["required"].as_bool().unwrap_or(true),
        "multiple":form["multiple"].as_bool().unwrap_or(false),
        "allow_custom":form["allow_custom"].as_bool().unwrap_or(false),"options":options})
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

pub(super) async fn answers(db: &mut PgConnection, p: &str, r: &str) -> Result<Vec<Value>, Error> {
    let selected: Vec<(String, String, String, String, Value)> = sqlx::query_as(
        "SELECT id::text,origin,form_revision::text,created_at::text,payload FROM checklist.request_responses
         WHERE project_id=$1 AND request_id=$2 AND origin IN ('owner_verified','legacy_human')
         ORDER BY created_at DESC,id LIMIT 10001")
        .bind(p).bind(r).fetch_all(&mut *db).await?;
    if selected.len() > 10000 {
        return Err(Error::ResultTooLarge);
    }
    let mut rows = Vec::with_capacity(selected.len());
    for (id, origin, revision, created, payload) in selected {
        let mut values = answers_text(&payload);
        for file in array(&payload["files"]) {
            let files = file_metadata(db, p, file).await?;
            values.push(
                json!({"field_id":file["file_request_id"],"text":file["explanation"].as_str(),
                "choice_ids":[],"files":files}),
            );
        }
        rows.push(json!({"id":id,"origin":origin,"form_revision":revision,"created_at":created,"values":values}));
    }
    Ok(rows)
}

fn answers_text(payload: &Value) -> Vec<Value> {
    array(&payload["answers"]).iter().map(|answer| {
        let choices: Vec<_> = array(&answer["option_ids"]).iter().filter_map(Value::as_str).collect();
        json!({"field_id":answer["question_id"],"text":answer["text"].as_str().or(answer["custom_text"].as_str()),
            "choice_ids":choices,"files":[]})
    }).collect()
}

async fn file_metadata(
    db: &mut PgConnection,
    project: &str,
    value: &Value,
) -> Result<Vec<Value>, Error> {
    let objects: Vec<_> = array(&value["object_refs"])
        .iter()
        .filter_map(|item| item["object_id"].as_str())
        .collect();
    let refs: Vec<_> = array(&value["reference_refs"])
        .iter()
        .filter_map(|item| item["attachment_id"].as_str())
        .collect();
    Ok(sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'display_name',display_name,'size',size::text,'sha256',encode(sha256,'hex'))
         FROM checklist.objects WHERE project_id=$1 AND id::text=ANY($2::text[]) AND bucket_role='managed'
         UNION ALL SELECT jsonb_build_object('id',id,'display_name',name,'size',size::text,'sha256',encode(sha256,'hex'))
         FROM checklist.attachments WHERE project_id=$1 AND id::text=ANY($3::text[]) AND NOT unlinked")
        .bind(project).bind(objects).bind(refs).fetch_all(db).await?)
}
