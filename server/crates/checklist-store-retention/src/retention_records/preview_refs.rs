mod json_parts;
mod large_scan;
mod proof_pass;
mod proof_store;
mod scan;
mod strings;

use super::failure;
use checklist_domain::identity::Digest;
use checklist_store_projects::Fault;
use checklist_store_retention_effects::record_proofs::Body;
use futures_util::TryStreamExt;
use json_parts::JsonParts;
use ring::digest::{Context, SHA256};
pub(super) use scan::{PreviewScan, prescan};
use serde::de::IgnoredAny;
use sqlx::PgConnection;
use std::collections::HashSet;
use std::io::Cursor;
use tokio::sync::mpsc;

const PAGE: i64 = 64;

#[derive(sqlx::FromRow)]
struct Preview {
    project: String,
    id: String,
    alias: String,
    source: String,
    inline: Vec<u8>,
    #[sqlx(flatten)]
    body: Body,
    row_xmin: String,
    is_recent: bool,
}

/// Read `cleanup_previews` against `targets`. With a covering `earlier`
/// snapshot prescan, unchanged rows reuse their prescanned results without
/// rereading `payload_parts` and only rows written since the snapshot are scanned.
pub(super) async fn matches<'a>(
    db: &mut PgConnection,
    targets: &HashSet<&'a str>,
    earlier: Option<&PreviewScan>,
    skip: impl Fn(&str, &str) -> bool,
    mut visit: impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    if targets.is_empty() {
        return Ok(());
    }
    if let Some(scan) = earlier.filter(|scan| scan.covers(targets)) {
        return scan::matches_since(db, scan, targets, &skip, &mut visit).await;
    }
    let token_limit = token_limit(targets);
    let mut cursor = (String::new(), String::new());
    loop {
        let page = sqlx::query_as::<_, Preview>(include_str!("preview_refs_all.sql"))
            .bind(&cursor.0)
            .bind(&cursor.1)
            .bind(PAGE)
            .bind(None::<&str>)
            .fetch_all(&mut *db)
            .await?;
        let Some(last) = page.last() else {
            return Ok(());
        };
        cursor = (last.project.clone(), last.id.clone());
        for row in page {
            if skip(&row.project, &row.source) {
                continue;
            }
            let found =
                scan_document(db, &row.inline, &row.body, targets, token_limit, false).await?;
            if !found.is_empty() {
                // The envelope identifies the detached payload, and its
                // checked SHA identifies the exact body under that ID.
                let hash = source_hash(&row.inline, &row.body, &row.alias)?;
                visit(row.project, row.source, hash, found)?;
            }
        }
    }
}

/// The Epic index has a lower inline parsing budget than the payload schema.
/// Prove these detached records against this retention plan's exact tokens.
/// A covering snapshot prescan lets unchanged >2 MB payloads skip any reread
/// under `epic_reference_fence FOR UPDATE`; otherwise stored proofs
/// (migration 070234) spare the reread of every unchanged body.
pub(super) async fn large_records<'a>(
    db: &mut PgConnection,
    targets: &HashSet<&'a str>,
    earlier: Option<&PreviewScan>,
    mut visit: impl FnMut(String, String, Digest, HashSet<&'a str>) -> Result<(), Fault>,
) -> Result<(), Fault> {
    if targets.is_empty() {
        return Ok(());
    }
    if let Some(scan) = earlier.filter(|scan| scan.covers(targets)) {
        return large_scan::large_records_since(db, scan, targets, &mut visit).await;
    }
    large_scan::large_records_direct(db, targets, &mut visit).await
}

async fn scan_document<'a>(
    db: &mut PgConnection,
    inline: &[u8],
    body: &Body,
    targets: &HashSet<&'a str>,
    limit: usize,
    validate_json: bool,
) -> Result<HashSet<&'a str>, Fault> {
    let mut finder = Strings::new(targets, limit);
    finder.read(inline)?;
    finder.end_document()?;
    read_body(db, body, &mut finder, validate_json).await?;
    Ok(finder.found)
}

fn token_limit(targets: &HashSet<&str>) -> usize {
    // A single decoded byte can take up to six encoded bytes (\uXXXX).
    2 + 6 * targets.iter().map(|token| token.len()).max().unwrap_or(0)
}

fn source_hash(inline: &[u8], body: &Body, alias: &str) -> Result<Digest, Fault> {
    let mut hash = Context::new(&SHA256);
    hash.update(inline);
    if let Some(sha) = &body.sha {
        hash.update(sha);
    }
    hash.update(alias.as_bytes());
    Digest::from_slice(hash.finish().as_ref()).map_err(unproved)
}

/// Stream the detached body into `finder` and check it against its metadata.
/// Returns the part-version fingerprint of what it read (see
/// `large_record_parts.sql`), empty when there is no detached body.
async fn read_body(
    db: &mut PgConnection,
    body: &Body,
    finder: &mut Strings<'_, '_>,
    validate_json: bool,
) -> Result<Vec<u8>, Fault> {
    let Some(payload) = body.payload else {
        return Ok(Vec::new());
    };
    // The overflow body did not pass the index's JSON parse. Check its
    // syntax with an iterative parser and at most one queued payload part.
    let validator = validate_json.then(|| {
        let (send, incoming) = mpsc::channel(1);
        let task = tokio::task::spawn_blocking(move || {
            serde_json::from_reader::<_, IgnoredAny>(JsonParts {
                incoming,
                part: Cursor::default(),
                utf8_tail: Vec::new(),
            })
        });
        (send, task)
    });
    let mut parts = sqlx::query_as::<_, (i32, String, Vec<u8>)>(
        "SELECT ordinal,xmin::text,data FROM checklist.payload_parts WHERE payload_id=$1 ORDER BY ordinal",
    )
    .bind(payload)
    .fetch(db);
    let (mut hash, mut versions) = (Context::new(&SHA256), Context::new(&SHA256));
    let (mut count, mut bytes) = (0, 0);
    while let Some((ordinal, xmin, data)) = parts.try_next().await? {
        if ordinal != count {
            return Err(unproved(()));
        }
        versions.update(format!(",{ordinal}:{xmin}").as_bytes());
        count += 1;
        bytes += data.len() as i64;
        hash.update(&data);
        finder.read(&data)?;
        if let Some((send, _)) = &validator {
            send.send(data).await.map_err(unproved)?;
        }
    }
    check_parts(body, count, bytes, hash)?;
    if let Some((send, task)) = validator {
        drop(send);
        task.await.map_err(unproved)?.map_err(unproved)?;
    }
    finder.end_document()?;
    Ok(versions.finish().as_ref().to_vec())
}

/// The streamed parts must match the body's stored part count, size and digest.
fn check_parts(body: &Body, count: i32, bytes: i64, hash: Context) -> Result<(), Fault> {
    let intact = body.parts == Some(count)
        && body.bytes == Some(bytes)
        && body.sha.as_deref() == Some(hash.finish().as_ref());
    intact.then_some(()).ok_or_else(|| unproved(()))
}

fn unproved<T>(_: T) -> Fault {
    failure("PURGE_LIMIT")
}

/// In JSON every quoted token is a key or a string value, at any depth.
/// Published payloads are JSON. Decode each potential match independently
/// and keep scanning across part boundaries, without building a JSON tree.
struct Strings<'a, 'b> {
    targets: &'b HashSet<&'a str>,
    found: HashSet<&'a str>,
    token: Vec<u8>,
    limit: usize,
    quoted: bool,
    escape: Escape,
    has_escape: bool,
    /// The token hash of every decoded string, once `collect_hashes` is on.
    hashes: Option<HashSet<i64>>,
}

#[derive(Clone, Copy)]
enum Escape {
    None,
    AfterBackslash {
        low_surrogate: bool,
    },
    Unicode {
        value: u16,
        remaining: u8,
        low_surrogate: bool,
    },
    NeedLowSurrogate,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surrogate_validation_is_independent_of_string_length() {
        let targets = HashSet::from(["referenced-note"]);
        let limit = token_limit(&targets);
        let padding = "x".repeat(2_100_000);
        for prefix in ["", padding.as_str()] {
            for (suffix, valid) in [
                (r"\uD83D\uDE00tail", true),
                (r"\uD83D", false),
                (r"\uDE00", false),
            ] {
                check_surrogate_case(prefix, suffix, valid, &targets, limit);
            }
        }
    }

    fn check_surrogate_case(
        prefix: &str,
        suffix: &str,
        valid: bool,
        targets: &HashSet<&str>,
        limit: usize,
    ) {
        let mut finder = Strings::new(targets, limit);
        finder
            .read(br#"{"note_id":"referenced-note","pad":""#)
            .unwrap();
        finder.read(prefix.as_bytes()).unwrap();
        let result = suffix
            .as_bytes()
            .chunks(1)
            .try_for_each(|part| finder.read(part))
            .and_then(|()| finder.read(br#""}"#))
            .and_then(|()| finder.end_document());

        if valid {
            result.unwrap();
            assert_eq!(&finder.found, targets);
        } else {
            assert!(
                matches!(result, Err(Fault::Rule("PURGE_LIMIT", _))),
                "accepted {suffix} after {} bytes",
                prefix.len()
            );
        }
        assert!(finder.token.len() <= limit + 1);
    }

    #[test]
    fn oversized_strings_require_adjacent_surrogates_and_valid_escapes() {
        let targets = HashSet::from(["x"]);
        let limit = token_limit(&targets);
        for (suffix, valid) in [
            (r"\ud800\udc00\uDbFf\uDfFf", true),
            (r"\\uD800", true),
            (r"\uD800x\uDC00", false),
            (r"\uD800\n\uDC00", false),
            (r"\uD800\u0041", false),
            (r"\uD800\uD800\uDC00", false),
            (r"\uD800\\uDC00", false),
            (r"\u00G0", false),
            (r"\q", false),
        ] {
            let mut finder = Strings::new(&targets, limit);
            let document = format!(r#"["{}{suffix}"]"#, "x".repeat(limit));
            let result = finder
                .read(document.as_bytes())
                .and_then(|()| finder.end_document());
            assert_eq!(result.is_ok(), valid, "{suffix}");
        }
    }
}
