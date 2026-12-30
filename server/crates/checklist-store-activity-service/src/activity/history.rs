use super::{
    ActivityRequest, AuthorizeActivity, Coverage, Cursor, CursorKey, HistoryQuery, Window,
};
use checklist_domain::identity::{Audience, identifier_valid};
mod queries;
mod resolve;

use checklist_store_core::{Error, Identity, Lane, Primary};
use checklist_store_projects::ReadError;
use futures_util::TryStreamExt;
use serde_json::{Value, json, value::RawValue};
use sqlx::PgConnection;
use std::{collections::BTreeSet, io::Write};

const NOTE_REVISIONS: i64 = 10;

struct ValidatedHistoryQuery<'a> {
    project: &'a str,
    mode: &'static str,
    id: &'a str,
    after: Option<&'a str>,
    limit: Option<i64>,
}

impl<'a> ValidatedHistoryQuery<'a> {
    fn validate(query: HistoryQuery<'a>) -> Result<Self, ReadError> {
        let (mode, id) = query.subject.parts(query.project);
        resolve::validate_subject(query.project, mode, id)?;
        Ok(Self {
            project: query.project,
            mode,
            id,
            after: query.after,
            limit: query.limit,
        })
    }
}

/// The sink must reserve capacity without waiting on the client. It may
/// publish the response only after the full snapshot has been encoded.
pub async fn activity_history(
    primary: &Primary,
    auth: &impl AuthorizeActivity,
    key: &CursorKey,
    query: HistoryQuery<'_>,
    output: &mut (impl Write + Send),
) -> Result<(), ReadError> {
    let query = ValidatedHistoryQuery::validate(query)?;
    let (mut tx, installation) = primary.begin(Lane::Snapshot).await?;
    let coverage = auth
        .authorize(
            &mut tx,
            ActivityRequest {
                method: "history_list",
                project: Some(query.project),
            },
        )
        .await?;
    coverage.check_subject(installation.authority_epoch)?;
    if !coverage.includes(query.project) || coverage.subject().audience() == Audience::Machine {
        return Err(Error::Unauthorized.into());
    }
    write_history(&mut tx, &coverage, primary.identity(), key, query, output).await?;
    tx.commit().await?;
    Ok(())
}

async fn write_history(
    db: &mut PgConnection,
    coverage: &Coverage,
    identity: Identity,
    key: &CursorKey,
    query: ValidatedHistoryQuery<'_>,
    output: &mut (impl Write + Send),
) -> Result<(), ReadError> {
    let ValidatedHistoryQuery {
        project,
        mode,
        id,
        after,
        ..
    } = query;
    let (resolved_id, subject, participant_revision) =
        resolve::resolve_and_subject(db, mode, project, id, coverage).await?;
    let id = resolved_id.as_str();
    let resolved_query = ValidatedHistoryQuery { id, ..query };
    let subject = subject.to_string();
    let window = Window::read(db).await?;
    let cursor = Cursor::new(
        key,
        window.now,
        "history",
        &coverage.binding(identity),
        &json!([
            mode,
            project,
            id,
            window.epoch,
            window.floor,
            participant_revision
        ]),
    )?;
    let boundary = after
        .map(|token| cursor.open(token))
        .transpose()?
        .unwrap_or(0);
    if boundary > window.head {
        return Err(Error::CursorReset.into());
    }

    let HistoryPage {
        ids,
        has_more,
        boundary,
    } = write_events(db, coverage, resolved_query, &subject, boundary, output).await?;
    output
        .write_all(b"],\"messages\":[")
        .map_err(output_error)?;
    hydrate(db, mode, project, id, ids, output).await?;
    write!(output, "],\"has_more\":{has_more},\"next_cursor\":").map_err(output_error)?;
    serde_json::to_writer(&mut *output, &cursor.seal(boundary)?).map_err(encode_error)?;
    output.write_all(b"}").map_err(output_error)?;
    Ok(())
}

struct HistoryPage {
    ids: BTreeSet<String>,
    has_more: bool,
    boundary: i64,
}

async fn write_events(
    db: &mut PgConnection,
    coverage: &Coverage,
    query: ValidatedHistoryQuery<'_>,
    subject: &str,
    mut boundary: i64,
    output: &mut (impl Write + Send),
) -> Result<HistoryPage, ReadError> {
    let limit = query.limit.unwrap_or(200).clamp(1, 200);
    let mut ids = BTreeSet::new();
    let mut event_count = 0;
    let mut has_more = false;
    output.write_all(b"{\"events\":[").map_err(output_error)?;
    let mut rows = sqlx::query_as::<_, (i64, String, Option<String>, Option<String>)>(
        queries::events_statement(query.mode),
    )
    .bind(query.project)
    .bind(query.id)
    .bind(boundary)
    .bind(limit + 1)
    .bind(query.mode)
    .bind(coverage.owner())
    .bind(coverage.subject().issuer_id())
    .bind(coverage.subject().generation())
    .fetch(db);
    while let Some((seq, event, message, reply)) = rows.try_next().await? {
        if event_count == limit {
            has_more = true;
            break;
        }
        ids.extend(
            [message, reply]
                .into_iter()
                .flatten()
                .filter(|id| identifier_valid(id)),
        );
        if event_count != 0 {
            output.write_all(b",").map_err(output_error)?;
        }
        write_fields(output, &event)?;
        write!(output, ",\"subject\":{subject}}}").map_err(output_error)?;
        event_count += 1;
        boundary = seq;
    }
    Ok(HistoryPage {
        ids,
        has_more,
        boundary,
    })
}

async fn subject(
    db: &mut PgConnection,
    mode: &str,
    project: &str,
    id: &str,
    coverage: &Coverage,
) -> Result<(Value, Option<i64>), Error> {
    let (value, revision) = match mode {
        "task" => sqlx::query_as::<_, (Value, Option<i64>)>(
            "SELECT jsonb_build_object('id',id,'key',key,'title',title),NULL::bigint FROM checklist.tickets
             WHERE project_id=$1 AND id=$2 AND NOT purged AND (NOT trashed OR $3)",
        ).bind(project).bind(id).bind(coverage.owner()).fetch_optional(db).await?,
        "triage" => sqlx::query_as(
            "SELECT jsonb_build_object('id',id,'key',key,'title',name),NULL::bigint FROM checklist.triages
             WHERE project_id=$1 AND id=$2",
        ).bind(project).bind(id).fetch_optional(db).await?,
        "epic" => sqlx::query_as(
            "SELECT jsonb_build_object('id',id,'key',key,'title',name),NULL::bigint FROM checklist.epics
             WHERE project_id=$1 AND id=$2",
        ).bind(project).bind(id).fetch_optional(db).await?,
        "conversation" => {
            let result = sqlx::query_as(
                "SELECT jsonb_build_object('id',c.id,'key',NULL,'title',COALESCE(c.details->>'title','')),
                        c.revision::bigint
                 FROM checklist.conversations c WHERE c.project_id=$1 AND c.id=$2
                   AND ($3 OR EXISTS (SELECT FROM checklist.conversation_participants p
                     WHERE p.project_id=c.project_id AND p.conversation_id=c.id
                       AND p.session_id=$4 AND p.generation=$5))",
            ).bind(project).bind(id).bind(coverage.owner()).bind(coverage.subject().issuer_id())
                .bind(coverage.subject().generation()).fetch_optional(db).await?;
            if result.is_none() && !coverage.owner() {
                return Err(Error::Unauthorized);
            }
            result
        }
        _ => sqlx::query_as(
            "SELECT jsonb_build_object('id',id,'key',NULL,'title',name),NULL::bigint FROM checklist.projects WHERE id=$1",
        ).bind(project).fetch_optional(db).await?,
    }.ok_or(Error::NotFound)?;
    Ok((value, revision))
}

fn write_row_closing(
    output: &mut impl Write,
    position: Option<i64>,
    count: i64,
    retracted: bool,
    parent_open: &mut bool,
) -> Result<(), ReadError> {
    if position.is_some() {
        return output.write_all(b"}").map_err(output_error);
    }
    *parent_open = true;
    let state = match (retracted, count) {
        (true, _) => "retracted",
        (false, 0) => "original",
        (false, _) => "corrected",
    };
    let truncated = count > NOTE_REVISIONS;
    write!(output, ",\"note_revision_state\":\"{state}\",\"note_revision_count\":{count},\"note_revisions_truncated\":{truncated},\"note_revisions\":[")
        .map_err(output_error)
}

fn write_hydrated_row(
    output: &mut impl Write,
    (fields, rich, position, count, retracted): (String, Option<String>, Option<i64>, i64, bool),
    parent_open: &mut bool,
) -> Result<(), ReadError> {
    if let Some(position) = position && position != count.min(NOTE_REVISIONS) {
        output.write_all(b",").map_err(output_error)?;
    } else if position.is_none() && *parent_open {
        output.write_all(b"]},").map_err(output_error)?;
    }
    write_fields(output, &fields)?;
    if let Some(source) = rich.as_deref() {
        let content: &RawValue = serde_json::from_str(source).map_err(|_| Error::Conflict)?;
        output.write_all(b",\"content\":").map_err(output_error)?;
        output.write_all(content.get().as_bytes()).map_err(output_error)?;
    }
    write_row_closing(output, position, count, retracted, parent_open)
}

async fn hydrate(
    db: &mut PgConnection,
    mode: &str,
    project: &str,
    id: &str,
    ids: BTreeSet<String>,
    output: &mut (impl Write + Send),
) -> Result<(), ReadError> {
    let Some(statement) = (!ids.is_empty())
        .then(|| queries::messages_statement(mode))
        .flatten()
    else {
        return Ok(());
    };
    let ids: Vec<_> = ids.into_iter().collect();
    let mut rows = sqlx::query_as::<_, (String, Option<String>, Option<i64>, i64, bool)>(statement)
        .bind(project)
        .bind(ids)
        .bind(id)
        .bind(NOTE_REVISIONS)
        .fetch(db);
    let mut parent_open = false;
    while let Some(row) = rows.try_next().await? {
        write_hydrated_row(output, row, &mut parent_open)?;
    }
    if parent_open {
        output.write_all(b"]}").map_err(output_error)?;
    }
    Ok(())
}

// Leave a PostgreSQL-generated JSON object open for additional fields.
fn write_fields(output: &mut impl Write, object: &str) -> Result<(), ReadError> {
    let fields = object.strip_suffix('}').ok_or(Error::Conflict)?;
    output.write_all(fields.as_bytes()).map_err(output_error)
}

fn encode_error(error: serde_json::Error) -> ReadError {
    error
        .io_error_kind()
        .map_or_else(|| Error::Conflict.into(), |kind| output_error(kind.into()))
}

fn output_error(error: std::io::Error) -> ReadError {
    if error.kind() == std::io::ErrorKind::WouldBlock {
        ReadError::Rule("PROJECTION_BUSY", json!({}))
    } else {
        Error::Conflict.into()
    }
}
