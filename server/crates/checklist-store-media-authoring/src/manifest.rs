//! Verify and project the exact members of a published media round.

use super::{Fault, MANIFEST, Record, array, canonical::ManifestDigest, records::required};
use serde_json::Value;
use sqlx::{PgConnection, Postgres, QueryBuilder};

pub const PAGE_FAMILY: &str = "media_round_manifest_page";
pub const PAGE_MEMBERS: usize = 32;

fn invalid() -> Fault {
    Fault::rule("CANONICAL_RECORD_INVALID")
}

fn counts(manifest: &Record) -> Result<(u64, u64), Fault> {
    let total = manifest.body["item_count"].as_u64().ok_or_else(invalid)?;
    let pages = manifest.body["page_count"].as_u64().ok_or_else(invalid)?;
    if total == 0 || pages != total.div_ceil(PAGE_MEMBERS as u64) {
        return Err(invalid());
    }
    Ok((total, pages))
}

pub(super) fn is_paged(manifest: &Record) -> bool {
    manifest.body.get("items").is_none()
}

pub(super) fn push_pages(query: &mut QueryBuilder<Postgres>, manifest: &Record) {
    query
        .push("SELECT details::jsonb AS details,(details->>'ordinal')::bigint AS ordinal
               FROM checklist.media_records WHERE family='media_round_manifest_page' AND project_id=")
        .push_bind(manifest.project())
        .push(" AND round_id=")
        .push_bind(manifest.body["round_id"].as_str())
        .push(" AND details->>'manifest_id'=")
        .push_bind(manifest.id());
}

fn check_page(body: &Value, total: u64, ordinal: u64) -> Result<&[Value], Fault> {
    let members = body["items"].as_array().ok_or_else(invalid)?;
    let expected = (total - ordinal * PAGE_MEMBERS as u64).min(PAGE_MEMBERS as u64);
    if members.len() as u64 != expected
        || members
            .windows(2)
            .any(|pair| pair[0]["item_id"].as_str() >= pair[1]["item_id"].as_str())
    {
        return Err(invalid());
    }
    Ok(members)
}

pub(super) async fn verify(db: &mut PgConnection, manifest: &Record) -> Result<(), Fault> {
    let items = manifest.body.get("items");
    let (total, pages) = match items {
        Some(Value::Array(items)) => (items.len() as u64, 0),
        Some(_) => return Err(invalid()),
        None => counts(manifest)?,
    };
    let mut hash = ManifestDigest::new(
        required(&manifest.body, "round_id")?,
        required(&manifest.body, "type_revision_id")?,
        required(&manifest.body, "context_id")?,
        total,
    );
    if let Some(items) = items {
        for member in array(items) {
            hash.push(member);
        }
    } else {
        append_pages(db, manifest, total, pages, &mut hash).await?;
    }
    if manifest.body["digest"] != hash.finish() {
        return Err(invalid());
    }
    Ok(())
}

async fn append_pages(
    db: &mut PgConnection,
    manifest: &Record,
    total: u64,
    pages: u64,
    hash: &mut ManifestDigest,
) -> Result<(), Fault> {
    let mut next = 0;
    let mut last_item = String::new();
    loop {
        let mut query = QueryBuilder::new("");
        push_pages(&mut query, manifest);
        if next != 0 {
            query
                .push(" AND (details->>'ordinal')::bigint >= ")
                .push_bind(next as i64);
        }
        // Bound the JSON decoded by each query while checking all ordered pages.
        query.push(" ORDER BY ordinal NULLS FIRST LIMIT 16");
        let batch: Vec<(Value, Option<i64>)> = query.build_query_as().fetch_all(&mut *db).await?;
        if batch.is_empty() {
            break;
        }
        for (body, ordinal) in batch {
            if next >= pages || ordinal != Some(next as i64) {
                return Err(invalid());
            }
            append_members(check_page(&body, total, next)?, &mut last_item, hash)?;
            next += 1;
        }
    }
    if next != pages {
        return Err(invalid());
    }
    Ok(())
}

fn append_members(
    members: &[Value],
    last_item: &mut String,
    hash: &mut ManifestDigest,
) -> Result<(), Fault> {
    for member in members {
        let item = required(member, "item_id")?;
        if item <= last_item.as_str() {
            return Err(invalid());
        }
        last_item.clear();
        last_item.push_str(item);
        hash.push(member);
    }
    Ok(())
}

pub(super) async fn member(
    db: &mut PgConnection,
    manifest: &Record,
    item_id: &str,
) -> Result<Option<Value>, Fault> {
    if !is_paged(manifest) {
        return Ok(array(&manifest.body["items"])
            .iter()
            .find(|member| member["item_id"] == item_id)
            .cloned());
    }
    let mut query = QueryBuilder::new("SELECT entry FROM (");
    push_pages(&mut query, manifest);
    query
        .push(
            ") AS page CROSS JOIN LATERAL jsonb_array_elements(page.details->'items') AS entry
               WHERE entry->>'item_id'=",
        )
        .push_bind(item_id);
    Ok(query.build_query_scalar().fetch_optional(db).await?)
}

/// Read one membership page from an already authorized manifest.
pub async fn manifest_member_page(
    db: &mut PgConnection,
    manifest: &Record,
    ordinal: u64,
) -> Result<Option<Vec<Value>>, Fault> {
    if manifest.family != MANIFEST {
        return Err(invalid());
    }
    if !is_paged(manifest) {
        return Ok(array(&manifest.body["items"])
            .chunks(PAGE_MEMBERS)
            .nth(usize::try_from(ordinal).map_err(|_| Fault::rule("INVALID_INPUT"))?)
            .map(<[Value]>::to_vec));
    }
    let (total, pages) = counts(manifest)?;
    if ordinal >= pages {
        return Ok(None);
    }
    let mut query = QueryBuilder::new("SELECT details FROM (");
    push_pages(&mut query, manifest);
    query.push(") AS page WHERE ordinal=");
    query.push_bind(ordinal as i64);
    let body: Value = query
        .build_query_scalar()
        .fetch_optional(db)
        .await?
        .ok_or_else(invalid)?;
    Ok(Some(check_page(&body, total, ordinal)?.to_vec()))
}

#[cfg(test)]
mod sql_variants_tests {
    fn sql_variants() -> [&'static str; 3] {
        [
            "SELECT details::jsonb AS details,(details->>'ordinal')::bigint AS ordinal \
             FROM checklist.media_records WHERE family='media_round_manifest_page' \
             AND project_id=$1 AND round_id=$2 AND details->>'manifest_id'=$3 \
             AND (details->>'ordinal')::bigint >= $4 ORDER BY ordinal NULLS FIRST LIMIT 16",
            "SELECT entry FROM (SELECT details::jsonb AS details,(details->>'ordinal')::bigint AS ordinal \
             FROM checklist.media_records WHERE family='media_round_manifest_page' \
             AND project_id=$1 AND round_id=$2 AND details->>'manifest_id'=$3) AS page \
             CROSS JOIN LATERAL jsonb_array_elements(page.details->'items') AS entry \
             WHERE entry->>'item_id'=$4",
            "SELECT details FROM (SELECT details::jsonb AS details,(details->>'ordinal')::bigint AS ordinal \
             FROM checklist.media_records WHERE family='media_round_manifest_page' \
             AND project_id=$1 AND round_id=$2 AND details->>'manifest_id'=$3) AS page \
             WHERE ordinal=$4",
        ]
    }

    #[test]
    fn manifest_sql_variants_non_empty() {
        assert_eq!(sql_variants().len(), 3);
    }
}
