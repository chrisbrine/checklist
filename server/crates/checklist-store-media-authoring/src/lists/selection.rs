use super::{
    Admission, Definition, Fault, LoadedPage, MAX_SNAPSHOT_BYTES, MAX_SNAPSHOT_ROWS, Record,
    config, filter, input, manifest, ordered_rows, parts, query::ids, required,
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
    let item_id_refs: Vec<&str> = item_ids.iter().map(String::as_str).collect();
    let (manifest, (definition, _)) = (manifest(db, round).await?, parts(db, round).await?);
    let schema = &definition.body["schema"];
    let parsed = Definition::parse(schema, required(&round.body, "type_id")?)?;
    let f = filter(args, &parsed)?;
    let query = input(
        round,
        manifest.as_ref(),
        &f,
        explicit.map(|_| item_id_refs.as_slice()),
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
    if let Some(m) = manifest {
        result["manifest_id"] = json!(m.id());
        result["manifest_digest"] = json!(required(&m.body, "digest")?);
    }
    if result.to_string().len() > MAX_SNAPSHOT_BYTES {
        return Err(Fault::rule("RESULT_TOO_LARGE"));
    }
    Ok(result)
}

fn build_selection_entry(
    round: &Record,
    loaded: &LoadedPage,
    reference: &Value,
) -> Result<Value, Fault> {
    let (item, target) = loaded.resolve(round, reference)?;
    let mut entry = json!({"item_id":item.id(),"expected_revision":reference["revision"],
        "target_id":target.id(),"review_basis_signature":reference["_manifest_basis"],
        "candidate_ids":array(&target.body["candidate_ids"]),"disposition":reference["disposition"],
        "title":target.body["title"]});
    let current = loaded.dispositions(round, &item, &target);
    if !current.is_empty() {
        entry["agent_suggestions"] = json!(current);
    }
    Ok(entry)
}

fn push_chunk(
    round: &Record,
    loaded: &LoadedPage,
    chunk: &[Value],
    entries: &mut Vec<Value>,
    bytes: &mut usize,
) -> Result<(), Fault> {
    for reference in chunk {
        let entry = build_selection_entry(round, loaded, reference)?;
        *bytes += entry.to_string().len();
        if *bytes > MAX_SNAPSHOT_BYTES {
            return Err(Fault::rule("RESULT_TOO_LARGE"));
        }
        entries.push(entry);
    }
    Ok(())
}

async fn selection_entries(
    db: &mut PgConnection,
    round: &Record,
    rows: Vec<Value>,
) -> Result<(Vec<Value>, usize), Fault> {
    let (mut entries, mut bytes, total) = (Vec::new(), 0usize, rows.len());
    let pub_rows: Vec<_> = rows
        .into_iter()
        .filter(|r| r["_manifest_revision"].is_number())
        .collect();
    for chunk in pub_rows.chunks(256) {
        let loaded = LoadedPage::load(db, round, chunk, true).await?;
        push_chunk(round, &loaded, chunk, &mut entries, &mut bytes)?;
    }
    let unpublished = total - entries.len();
    Ok((entries, unpublished))
}
