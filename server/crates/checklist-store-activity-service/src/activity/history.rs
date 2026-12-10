use super::{
    ActivityRequest, AuthorizeActivity, Coverage, Cursor, CursorKey, HistoryQuery, Window,
};
use checklist_domain::identity::{Audience, identifier_valid};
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
        if !identifier_valid(id) || !identifier_valid(query.project) {
            return Err(Error::InvalidInput.into());
        }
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
    if !coverage.includes(query.project) || coverage.subject.audience() == Audience::Machine {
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
    let (resolved_id, subject, participant_revision) = resolve::resolve_and_subject(db, mode, project, id, coverage).await?;
    let id = resolved_id.as_str();
    let resolved_query = ValidatedHistoryQuery { id, ..query };
    let subject = subject.to_string();
    let window = Window::read(db).await?;
    let cursor = Cursor::new(key, window.now, "history", &coverage.binding(identity), &json!([mode, project, id, window.epoch, window.floor, participant_revision]))?;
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
    let statement = if query.mode == "backup" {
        BACKUPS
    } else {
        SUBJECT_EVENTS
    };
    let mut rows = sqlx::query_as::<_, (i64, String, Option<String>, Option<String>)>(statement)
        .bind(query.project)
        .bind(query.id)
        .bind(boundary)
        .bind(limit + 1)
        .bind(query.mode)
        .bind(coverage.owner())
        .bind(coverage.subject.issuer_id())
        .bind(coverage.subject.generation())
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
            ).bind(project).bind(id).bind(coverage.owner()).bind(coverage.subject.issuer_id())
                .bind(coverage.subject.generation()).fetch_optional(db).await?;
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

const SUBJECT_EVENTS: &str = "
    WITH candidates AS (
        SELECT e.*,NULL::text AS message_id
        FROM checklist.events e
        WHERE e.project_id=$1 AND e.entity_id=$2 AND e.seq>$3
          AND (e.entity_kind IS NULL OR e.entity_kind=$5 OR ($5='task' AND (
               e.entity_kind='ticket' OR (e.entity_kind='request' AND e.kind='human_request_answered'
                 AND EXISTS (SELECT FROM checklist.human_requests r
                   WHERE r.project_id=e.project_id AND r.id=e.payload->>'request_id'
                     AND r.task_id=e.entity_id))))
               OR ($5 IN ('triage','epic') AND e.entity_kind='group'))
        UNION ALL
        SELECT e.*,m.id::text
        FROM checklist.messages m JOIN checklist.events e
          ON (e.project_id,e.entity_id)=(m.project_id,m.id)
        WHERE m.project_id=$1 AND e.seq>$3 AND e.entity_kind='message' AND e.kind='message_saved'
          AND (($5='task' AND m.task_id=$2 AND m.conversation_id IS NULL)
            OR ($5='triage' AND m.triage_id=$2 AND m.conversation_id IS NULL)
            OR ($5='epic' AND m.epic_id=$2 AND m.conversation_id IS NULL)
            OR ($5='conversation' AND m.conversation_id=$2))
    )
    SELECT e.seq,jsonb_build_object(
        'id',e.id,'actor',e.actor,'kind',e.kind,'occurred_at',e.occurred_at,
        'data',CASE WHEN e.message_id IS NULL THEN e.payload
                    ELSE e.payload || jsonb_build_object('message_id',e.message_id) END)::text,
        COALESCE(e.message_id,
            CASE WHEN jsonb_typeof(e.payload->'message_id')='string' THEN e.payload->>'message_id' END),
        CASE WHEN jsonb_typeof(e.payload->'reply_id')='string' THEN e.payload->>'reply_id' END
    FROM candidates e
    WHERE CASE e.visibility
          WHEN 'project' THEN true
          WHEN 'owner' THEN $6
          WHEN 'session' THEN $6 OR e.visibility_key=$7
          WHEN 'conversation' THEN $6 OR EXISTS (
            SELECT FROM checklist.conversation_participants c WHERE c.project_id=e.project_id
              AND c.conversation_id=e.visibility_key AND c.session_id=$7 AND c.generation=$8)
          ELSE false END
    ORDER BY e.seq LIMIT $4";

const BACKUPS: &str = "
    SELECT e.seq,jsonb_build_object(
        'id',e.id,'actor',e.actor,'kind',e.kind,'occurred_at',e.occurred_at,'data',
        jsonb_strip_nulls(jsonb_build_object(
           'origin',e.payload->'origin','session_id',e.payload->'session_id',
           'command_id',COALESCE(e.payload->'command_id',to_jsonb(o.command_id),g.details->'command_id'),
           'operation_id',e.payload->'operation_id','manifest_sha256',e.payload->'manifest_sha256',
           'reason',e.payload->'reason','captured_at',COALESCE(e.payload->'captured_at',g.details->'captured_at'),
           'verified_at',COALESCE(e.payload->'verified_at',to_jsonb(g.verified_at)))))::text,
        NULL::text,NULL::text
    FROM (
       SELECT * FROM checklist.events
       WHERE kind='backup_created' AND seq>$3 AND $2::text=$1::text AND $5::text='backup'
         AND ((project_id=$1 AND (visibility='project' OR $6 AND visibility='owner'
               OR visibility='session' AND visibility_key=$7 AND $8::bigint>0))
            OR (project_id IS NULL AND payload->>'origin' IN ('human_ui','service')
                AND jsonb_typeof(payload->'project_ids')='array' AND (payload->'project_ids') ? $1))
       ORDER BY seq LIMIT $4
    ) e LEFT JOIN checklist.backup_generations g ON g.id=e.payload->>'operation_id'
    LEFT JOIN checklist.operations o ON o.id=CASE
        WHEN e.payload->>'operation_id' ~ '^[a-fA-F0-9]{8}(-[a-fA-F0-9]{4}){3}-[a-fA-F0-9]{12}$'
        THEN (e.payload->>'operation_id')::uuid END
      AND o.method='backup_create' AND o.principal=e.actor AND (o.project_id IS NULL OR o.project_id=$1)
    ORDER BY e.seq";

// Match both the event references and the linked revisions within the same subject.
// The window counts all links, while only the newest ten bodies reach the projection.
const HISTORY_MESSAGES: &str = "
    WITH scoped AS NOT MATERIALIZED (
        SELECT id,storage_order,created_at,kind,details->>'correction_of' AS original_id
        FROM checklist.messages
        WHERE project_id=$1 AND CASE $3
            WHEN 'task' THEN task_id=$4 AND conversation_id IS NULL
            WHEN 'triage' THEN triage_id=$4 AND conversation_id IS NULL
            WHEN 'epic' THEN epic_id=$4 AND conversation_id IS NULL
            WHEN 'conversation' THEN conversation_id=$4 ELSE false END
    ), selected AS (
        SELECT id,storage_order,created_at FROM scoped WHERE id=ANY($2::text[])
    ), linked AS (
        SELECT r.id,p.id AS parent_id,
            row_number() OVER (PARTITION BY p.id ORDER BY r.storage_order DESC) AS position,
            count(*) OVER (PARTITION BY p.id) AS revision_count,
            bool_or(r.kind='retraction') OVER (PARTITION BY p.id) AS retracted
        FROM scoped r JOIN selected p ON r.original_id=p.id
    ), entries AS (
        SELECT p.id,p.id AS parent_id,NULL::bigint AS position,
            COALESCE(l.revision_count,0) AS revision_count,COALESCE(l.retracted,false) AS retracted
        FROM selected p LEFT JOIN linked l ON l.parent_id=p.id AND l.position=1
        UNION ALL
        SELECT id,parent_id,position,revision_count,retracted FROM linked WHERE position<=$5
    )
    SELECT jsonb_strip_nulls(jsonb_build_object(
            'id',m.id,'project_id',m.project_id,'revision',m.revision,'body',m.body,'kind',m.kind,
            'author',m.author,'author_session_id',COALESCE(m.author_session_id::text,
              CASE m.author_kind WHEN 'owner' THEN 'human' ELSE m.author END),
            'author_display',CASE m.author_kind WHEN 'owner' THEN 'You' WHEN 'system' THEN 'Checklist'
                ELSE COALESCE(s.details->>'label','Worker') END,
            'task_id',m.task_id,'triage_id',m.triage_id,'epic_id',m.epic_id,'conversation_id',m.conversation_id,
            'reply_to',m.reply_to,'audience',m.audience,'requires_action',m.requires_action,
            'origin',CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END,
            'created_at',m.created_at,'health_request',m.details->'health_request',
            'protected_notice',m.details->'protected_notice','correction_of',m.details->'correction_of',
            'corrected_origin',m.details->'corrected_origin','direction_effect',m.details->'direction_effect',
            'direction_already_addressed',m.details->'direction_already_addressed',
            'direction_already_acknowledged',m.details->'direction_already_acknowledged',
            'content_schema_version',m.details->'content_schema_version',
            'content_digest',m.details->'content_digest'))::text,
        m.content_source,entry.position,entry.revision_count,entry.retracted
    FROM entries entry
    JOIN selected parent ON parent.id=entry.parent_id
    JOIN checklist.messages m ON m.project_id=$1 AND m.id=entry.id
    LEFT JOIN checklist.sessions s ON s.id=m.author_session_id
    ORDER BY parent.created_at,parent.storage_order,entry.position DESC NULLS FIRST";

async fn hydrate(
    db: &mut PgConnection,
    mode: &str,
    project: &str,
    id: &str,
    ids: BTreeSet<String>,
    output: &mut (impl Write + Send),
) -> Result<(), ReadError> {
    if ids.is_empty() || mode == "backup" || mode == "project" {
        return Ok(());
    }
    let ids: Vec<_> = ids.into_iter().collect();
    let mut rows =
        sqlx::query_as::<_, (String, Option<String>, Option<i64>, i64, bool)>(HISTORY_MESSAGES)
            .bind(project)
            .bind(ids)
            .bind(mode)
            .bind(id)
            .bind(NOTE_REVISIONS)
            .fetch(db);
    let mut parent_open = false;
    while let Some((fields, rich, position, count, retracted)) = rows.try_next().await? {
        if let Some(position) = position {
            if position != count.min(NOTE_REVISIONS) {
                output.write_all(b",").map_err(output_error)?;
            }
        } else if parent_open {
            output.write_all(b"]},").map_err(output_error)?;
        }
        write_fields(output, &fields)?;
        if let Some(source) = rich.as_deref() {
            let content: &RawValue = serde_json::from_str(source).map_err(|_| Error::Conflict)?;
            output.write_all(b",\"content\":").map_err(output_error)?;
            output
                .write_all(content.get().as_bytes())
                .map_err(output_error)?;
        }
        if position.is_some() {
            output.write_all(b"}").map_err(output_error)?;
        } else {
            parent_open = true;
            let state = match (retracted, count) {
                (true, _) => "retracted",
                (false, 0) => "original",
                (false, _) => "corrected",
            };
            let truncated = count > NOTE_REVISIONS;
            write!(output, ",\"note_revision_state\":\"{state}\",\"note_revision_count\":{count},\"note_revisions_truncated\":{truncated},\"note_revisions\":[")
                .map_err(output_error)?;
        }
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
