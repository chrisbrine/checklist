use super::*;
use checklist_domain::identity::identifier_valid;
use checklist_store_projects::workspace;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    attachment_id: String,
    revision: i64,
    sha256: Digest,
}

#[derive(Serialize)]
pub(super) struct Picked {
    #[serde(flatten)]
    reference: Reference,
    file_request_id: String,
    kind: &'static str,
}

pub(super) fn add(
    selected: &mut Vec<Picked>,
    file: &Value,
    refs: &[Value],
    form_kind: Option<&str>,
) -> Result<(), Fault> {
    let file_request_id = required_id(file, "file_request_id")?;
    let kind = if form_kind == Some("directory") {
        "directory"
    } else {
        "file"
    };
    let mut seen = BTreeSet::new();
    for reference in refs {
        let reference: Reference =
            serde_json::from_value(reference.clone()).map_err(|_| Fault::code("INVALID_INPUT"))?;
        if !identifier_valid(&reference.attachment_id)
            || !(1..=9_007_199_254_740_991).contains(&reference.revision)
            || !seen.insert(reference.attachment_id.clone())
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        selected.push(Picked {
            reference,
            file_request_id: file_request_id.to_owned(),
            kind,
        });
    }
    Ok(())
}

pub(super) async fn validate(
    db: &mut PgConnection,
    work: &Write<'_>,
    task: &str,
    request: &Request,
    selected: &[Picked],
) -> Result<(), Fault> {
    if selected.is_empty() {
        return Ok(());
    }
    let proof = work
        .actor
        .proof
        .ok_or_else(|| Fault::code("HUMAN_CHANNEL_REQUIRED"))?;
    let workspace = workspace::current(db, work.project, true)
        .await?
        .ok_or_else(|| Fault::code("FILE_ACCESS_REQUIRED"))?;
    let count: i64 = sqlx::query_scalar(include_str!("selected.sql"))
        .bind(serde_json::to_value(selected).map_err(|_| Error::InvalidInput)?)
        .bind(work.project)
        .bind(task)
        .bind(&request.id)
        .bind(request.form_revision)
        .bind(workspace.revision)
        .bind(proof)
        .fetch_one(db)
        .await?;
    if count != selected.len() as i64 {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    Ok(())
}
