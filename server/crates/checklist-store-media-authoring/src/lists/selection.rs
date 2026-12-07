use super::{
    Admission, Definition, Fault, MAX_SNAPSHOT_BYTES, MAX_SNAPSHOT_ROWS, Record, config, filter,
    input, manifest, ordered_rows, parts, query::ids, required, scoped_target, suggestions,
};
use crate::{array, rounds::token};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(crate) async fn bulk_selection(
    db: &mut PgConnection,
    round: &Record,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    let explicit = args.get("item_ids");
    if args.get("list").is_none() || explicit.is_some() == args.get("filter").is_some() {
        return Err(Fault::rule("INVALID_INPUT"));
    }
    let item_ids = ids(explicit, MAX_SNAPSHOT_ROWS as usize)?;
    let manifest = manifest(db, round).await?;
    let (definition, _) = parts(db, round).await?;
    let schema = &definition.body["schema"];
    let definition = Definition::parse(schema, required(&round.body, "type_id")?)?;
    let query = input(
        round,
        manifest.as_ref(),
        &filter(args, &definition)?,
        explicit.map(|_| item_ids.as_slice()),
    );
    let list = config(args.get("list"), schema)?;
    let rows = ordered_rows(db, query, &list, schema, MAX_SNAPSHOT_ROWS + 1).await?;
    if rows.len() > MAX_SNAPSHOT_ROWS as usize {
        return Err(Fault::rule("RESULT_TOO_LARGE"));
    }
    if explicit.is_some() && rows.len() != item_ids.len() {
        return Err(Fault::rule("NOT_FOUND"));
    }
    let (entries, unpublished) = selection_entries(db, round, rows).await?;
    let mut result = json!({"round_id":round.id(),"expected_revision":round.body["revision"],
        "observed_context_token":token(db, round, auth).await?,"state":round.body["state"],
        "context_attention":!array(&round.body["attention_ids"]).is_empty(),
        "selected_count":entries.len(),"entries":entries,"unpublished":unpublished});
    if let Some(manifest) = manifest {
        result["manifest_id"] = json!(manifest.id());
        result["manifest_digest"] = json!(required(&manifest.body, "digest")?);
    }
    if result.to_string().len() > MAX_SNAPSHOT_BYTES {
        return Err(Fault::rule("RESULT_TOO_LARGE"));
    }
    Ok(result)
}

async fn selection_entries(
    db: &mut PgConnection,
    round: &Record,
    rows: Vec<Value>,
) -> Result<(Vec<Value>, usize), Fault> {
    let mut entries = Vec::new();
    let mut bytes = 0;
    let total = rows.len();
    for reference in rows
        .into_iter()
        .filter(|row| row["_manifest_revision"].is_number())
    {
        let (item, target) = scoped_target(db, round, &reference).await?;
        let mut entry = json!({"item_id":item.id(),"expected_revision":reference["revision"],
            "target_id":target.id(),"review_basis_signature":reference["_manifest_basis"],
            "candidate_ids":array(&target.body["candidate_ids"]),"disposition":reference["disposition"],
            "title":target.body["title"]});
        let current = suggestions(db, round, &item, &target).await?.1;
        if !current.is_empty() {
            entry["agent_suggestions"] = json!(
                current
                    .iter()
                    .map(|s| &s["disposition"])
                    .collect::<Vec<_>>()
            );
        }
        bytes += entry.to_string().len();
        if bytes > MAX_SNAPSHOT_BYTES {
            return Err(Fault::rule("RESULT_TOO_LARGE"));
        }
        entries.push(entry);
    }
    let unpublished = total - entries.len();
    Ok((entries, unpublished))
}
