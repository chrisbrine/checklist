use super::*;

/// Adds what the Media review page draws beside the files of each take: which file is a reference, the
/// title of its round, how many candidates it has, the frame rate and the current suggestion. It lists the files in the order of the Mac card. As with the files themselves, a row gets it only when the reader
/// may read the media of its project. A row whose records cannot be read keeps its files alone.
pub(super) async fn add(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    rows: &mut [Value],
) -> Result<(), Error> {
    let shown: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            let project = row["project_id"].as_str();
            row["kind"] == "media" && project.is_some_and(|id| scope.media_ids.contains(&id))
        })
        .map(|(place, row)| {
            json!({"place":place,"project_id":row["project_id"],"round_id":row["round_id"],
                "id":row["id"],"target_id":row["target_id"]})
        })
        .collect();
    if shown.is_empty() {
        return Ok(());
    }
    let found: Vec<(i32, Value, Value)> = sqlx::query_as(include_str!("review.sql"))
        .bind(Value::Array(shown))
        .fetch_all(db)
        .await?;
    for (place, review, files) in found {
        let row = usize::try_from(place).ok().and_then(|at| rows.get_mut(at));
        let row = row.ok_or(Error::Conflict)?;
        if let Some(originals) = row["originals"].as_array_mut() {
            describe(originals, &files);
        }
        row["review"] = review;
    }
    Ok(())
}

/// How many review types are turned on. A project with one has a Media review tab, also when nothing waits (CL-877).
pub(super) async fn types(db: &mut PgConnection, scope: &Scope<'_>) -> Result<i64, Error> {
    let count = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records WHERE project_id=ANY($1::text[])
           AND family='media_review_type' AND details->'enabled'='true'",
    );
    Ok(count.bind(&scope.ids).fetch_one(db).await?)
}

/// Puts the files of a take in the order of the Mac card and says of each one what it is. `files` has the answers by file.
fn describe(originals: &mut [Value], files: &Value) {
    let file = |original: &Value| &files[original["reference_id"].as_str().unwrap_or_default()];
    originals.sort_by_key(|original| file(original)["order"].as_i64().unwrap_or(i64::MAX));
    for original in originals {
        for name in ["candidate", "reference", "take"] {
            original[name] = file(original)[name].clone();
        }
    }
}
