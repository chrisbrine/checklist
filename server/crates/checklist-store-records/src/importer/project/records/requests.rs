use super::super::target::{Target, WriteQuery as _};
use super::{Record, optional_time, pg_text, sql_json};
use crate::importer::{Error, Result, bundle::integer};
use serde_json::Value;

pub(super) async fn responses(db: &mut Target<'_>, record: &Record<'_>) -> Result<()> {
    for response in record.body["responses"].as_array().into_iter().flatten() {
        response_row(db, record, response).await?;
    }
    Ok(())
}

async fn response_row(db: &mut Target<'_>, record: &Record<'_>, response: &Value) -> Result<()> {
    let origin = match response["origin"].as_str() {
        Some("human_ui" | "owner_verified" | "legacy_human") => "legacy_human",
        _ => "legacy_other",
    };
    sqlx::query(
        "INSERT INTO checklist.request_responses (project_id,id,request_id,revision,form_revision,origin,created_at,payload)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    ).bind(record.project).bind(pg_text(&response["id"])?).bind(record.id)
        .bind(legacy_revision(response, "revision")?)
        .bind(legacy_revision(response, "form_revision")?)
        .bind(origin).bind(optional_time(&response["created_at"])?).bind(sql_json(response))
        .write(db).await?;
    Ok(())
}

pub(super) fn legacy_revision(body: &Value, field: &str) -> Result<i64> {
    let revision = body.get(field).map(integer).transpose()?.unwrap_or(1);
    if revision <= 0 {
        return Err(Error::Invalid("non-positive legacy revision"));
    }
    Ok(revision)
}

pub(super) fn legacy_flag(body: &Value, field: &str) -> Result<bool> {
    body.get(field)
        .map_or(Some(false), Value::as_bool)
        .ok_or(Error::Invalid("legacy flag is not boolean"))
}

#[cfg(test)]
mod tests {
    use super::{legacy_flag, legacy_revision};
    use serde_json::json;

    #[test]
    fn request_and_response_revisions_default_only_on_absence() {
        for field in ["revision", "form_revision"] {
            assert_eq!(legacy_revision(&json!({}), field).unwrap(), 1);
            assert_eq!(legacy_revision(&json!({field: 7}), field).unwrap(), 7);
            assert!(legacy_revision(&json!({field: null}), field).is_err());
            assert!(legacy_revision(&json!({field: 0}), field).is_err());
            assert!(legacy_revision(&json!({field: -1}), field).is_err());
        }
    }

    #[test]
    fn request_flags_default_only_on_absence() {
        for field in ["blocking", "owner_snoozed"] {
            assert!(!legacy_flag(&json!({}), field).unwrap());
            assert!(legacy_flag(&json!({field: true}), field).unwrap());
            assert!(legacy_flag(&json!({field: null}), field).is_err());
        }
    }
}
