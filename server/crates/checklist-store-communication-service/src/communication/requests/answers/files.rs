use super::*;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectedObject {
    object_id: Uuid,
    object_version: i64,
    sha256: Digest,
}

pub(super) async fn validated_files(
    db: &mut PgConnection,
    work: &Write<'_>,
    task: &str,
    form: &Value,
    args: &Value,
    requires_complete: bool,
) -> Result<Vec<Value>, Fault> {
    let files = entry_array(args, "files", "file_request_id", 30)?;
    let specs = entry_array(form, "file_requests", "id", 30)?;
    if requires_complete
        && let Some(missing) = specs.iter().find(|spec| {
            spec["required"] != false
                && !files
                    .iter()
                    .any(|file| file["file_request_id"] == spec["id"])
        })
    {
        return Err(Fault::Rule(
            "ANSWER_INCOMPLETE",
            json!({"file_request_id":missing["id"]}),
        ));
    }
    let selected_objects = selected_objects(&files, &specs)?;
    if !selected_objects.is_empty() {
        let mut ids = Vec::with_capacity(selected_objects.len());
        let mut versions = Vec::with_capacity(selected_objects.len());
        let mut digests = Vec::with_capacity(selected_objects.len());
        for (id, (version, digest)) in selected_objects {
            ids.push(id);
            versions.push(version);
            digests.push(digest.as_bytes().to_vec());
        }
        let current: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT id) FROM (
               SELECT o.id FROM unnest($1::uuid[],$2::bigint[],$3::bytea[]) selected(id,version,digest)
               JOIN checklist.objects o ON (o.id,o.object_version,o.sha256)=(selected.id,selected.version,selected.digest)
               JOIN checklist.uploads u ON u.object_id=o.id
               JOIN checklist.object_references r ON r.object_id=o.id AND r.project_id=o.project_id
                 AND r.ticket_id=o.ticket_id AND r.ref_kind='attachment' AND r.representation='original'
               WHERE o.project_id=$4 AND o.ticket_id=$5 AND u.principal=$6 AND u.state='published'
                 AND r.active AND o.kind='attachment' AND o.bucket_role='managed' AND o.state='available'
               ORDER BY o.id,u.id,r.ref_id FOR SHARE OF o,u,r
             ) matched",
        ).bind(&ids).bind(versions).bind(digests).bind(work.project).bind(task).bind(&work.actor.principal)
            .fetch_one(&mut *db).await?;
        if current != ids.len() as i64 {
            return Err(Fault::code("FILE_ACCESS_REQUIRED"));
        }
    }
    Ok(files.into_iter().cloned().collect())
}

fn selected_objects(
    files: &[&Value],
    specs: &[&Value],
) -> Result<BTreeMap<Uuid, (i64, Digest)>, Fault> {
    let mut selected_objects = BTreeMap::new();
    for file in files {
        let spec = specs
            .iter()
            .find(|spec| spec["id"] == file["file_request_id"])
            .ok_or_else(|| Fault::code("REQUEST_CHANGED"))?;
        let kind = spec["kind"].as_str().or_else(|| spec["selection"].as_str());
        if kind == Some("directory") || file.get("object_refs").is_none() {
            return Err(Fault::code("FILE_ACCESS_REQUIRED"));
        }
        validate_file_fields(file, spec)?;
        let limit = if spec["multiple"] == true { 100 } else { 1 };
        let refs = file["object_refs"]
            .as_array()
            .filter(|refs| (1..=limit).contains(&refs.len()))
            .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        let mut seen = BTreeSet::new();
        for selected in refs {
            let selected: SelectedObject = serde_json::from_value(selected.clone())
                .map_err(|_| Fault::code("INVALID_INPUT"))?;
            if selected.object_version <= 0 || !seen.insert(selected.object_id) {
                return Err(Fault::code("INVALID_INPUT"));
            }
            let expected = (selected.object_version, selected.sha256);
            if selected_objects
                .insert(selected.object_id, expected)
                .is_some_and(|prior| prior != expected)
            {
                return Err(Fault::code("FILE_ACCESS_REQUIRED"));
            }
        }
    }

    Ok(selected_objects)
}

fn validate_file_fields(file: &Value, spec: &Value) -> Result<(), Fault> {
    if file.as_object().is_none_or(|fields| {
        fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "file_request_id" | "object_refs" | "explanation"
            )
        })
    }) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if let Some(explanation) = file.get("explanation")
        && (spec["optional_explanation"] != true
            || explanation
                .as_str()
                .is_none_or(|text| text.is_empty() || text.len() > 16_000 || text.contains('\0')))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_explanation_requires_an_exact_question_opt_in_and_closed_fields() {
        let allowed = json!({"optional_explanation":true});
        let file = json!({"file_request_id":"fixture","object_refs":[],"explanation":"Compare this output"});
        assert!(validate_file_fields(&file, &allowed).is_ok());
        assert!(validate_file_fields(&file, &json!({})).is_err());
        for value in [
            Value::Null,
            json!({"text":"fixture"}),
            json!("x".repeat(16_001)),
            json!("x\0y"),
        ] {
            let mut invalid = file.clone();
            invalid["explanation"] = value;
            assert!(validate_file_fields(&invalid, &allowed).is_err());
        }
        let mut invalid = file;
        invalid["location"] = json!("fixture");
        assert!(validate_file_fields(&invalid, &allowed).is_err());
    }
}
