macro_rules! subject_events_sql {
    () => {
        subject_events_sql!(@inner "")
    };
    ($predicate:literal) => {
        subject_events_sql!(
            @inner
            concat!(
                " UNION ALL
                  SELECT e.*,m.id::text
                  FROM checklist.messages m JOIN checklist.events e
                    ON (e.project_id,e.entity_id)=(m.project_id,m.id)
                  WHERE m.project_id=$1 AND e.seq>$3 AND e.entity_kind='message' AND e.kind='message_saved'
                    AND ",
                $predicate
            )
        )
    };
    (@inner $message_branch:expr) => {
        concat!(
            "WITH candidates AS (
                SELECT e.*,NULL::text AS message_id
                FROM checklist.events e
                WHERE e.project_id=$1 AND e.entity_id=$2 AND e.seq>$3
                  AND (e.entity_kind IS NULL OR e.entity_kind=$5 OR ($5='task' AND (
                       e.entity_kind='ticket' OR (e.entity_kind='request' AND e.kind='human_request_answered'
                         AND EXISTS (SELECT FROM checklist.human_requests r
                           WHERE r.project_id=e.project_id AND r.id=e.payload->>'request_id'
                             AND r.task_id=e.entity_id))))
                       OR ($5 IN ('triage','epic') AND e.entity_kind='group'))",
            $message_branch,
            ")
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
            ORDER BY e.seq LIMIT $4"
        )
    };
}

const SUBJECT_EVENTS_TASK: &str = subject_events_sql!("m.task_id=$2 AND m.conversation_id IS NULL");
const SUBJECT_EVENTS_TRIAGE: &str =
    subject_events_sql!("m.triage_id=$2 AND m.conversation_id IS NULL");
const SUBJECT_EVENTS_EPIC: &str = subject_events_sql!("m.epic_id=$2 AND m.conversation_id IS NULL");
const SUBJECT_EVENTS_CONVERSATION: &str = subject_events_sql!("m.conversation_id=$2");
const SUBJECT_EVENTS_PROJECT: &str = subject_events_sql!();
const BACKUPS: &str = include_str!("../backup_history.sql");

pub(super) fn events_statement(mode: &str) -> &'static str {
    match mode {
        "backup" => BACKUPS,
        "task" => SUBJECT_EVENTS_TASK,
        "triage" => SUBJECT_EVENTS_TRIAGE,
        "epic" => SUBJECT_EVENTS_EPIC,
        "conversation" => SUBJECT_EVENTS_CONVERSATION,
        _ => SUBJECT_EVENTS_PROJECT,
    }
}

// Match both the event references and the linked revisions within the same subject.
// The window counts all links, while only the newest ten bodies reach the projection.
macro_rules! history_messages_sql {
    ($predicate:literal) => {
        concat!(
            "WITH scoped AS NOT MATERIALIZED (
                SELECT id,storage_order,created_at,kind,details->>'correction_of' AS original_id
                FROM checklist.messages
                WHERE project_id=$1 AND ",
            $predicate,
            "), selected AS (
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
                SELECT id,parent_id,position,revision_count,retracted FROM linked WHERE position<=$4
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
                    'purpose',m.details->'purpose','purpose_label',m.details->'purpose_label',
                    'action_requested',m.details->'action_requested',
                    'related_tickets',m.details->'related_tickets',
                    'evidence_refs',m.details->'evidence_refs',
                    'text_fallback',m.details->'text_fallback',
                    'grants_authority',m.details->'grants_authority',
                    'provenance',m.details->'provenance',
                    'expected_response',m.details->'expected_response',
                    'content_schema_version',m.details->'content_schema_version',
                    'content_digest',m.details->'content_digest'))::text,
                m.content_source,entry.position,entry.revision_count,entry.retracted
            FROM entries entry
            JOIN selected parent ON parent.id=entry.parent_id
            JOIN checklist.messages m ON m.project_id=$1 AND m.id=entry.id
            LEFT JOIN checklist.sessions s ON s.id=m.author_session_id
            ORDER BY parent.created_at,parent.storage_order,entry.position DESC NULLS FIRST"
        )
    };
}

const HISTORY_MESSAGES_TASK: &str = history_messages_sql!("task_id=$3 AND conversation_id IS NULL");
const HISTORY_MESSAGES_TRIAGE: &str =
    history_messages_sql!("triage_id=$3 AND conversation_id IS NULL");
const HISTORY_MESSAGES_EPIC: &str = history_messages_sql!("epic_id=$3 AND conversation_id IS NULL");
const HISTORY_MESSAGES_CONVERSATION: &str = history_messages_sql!("conversation_id=$3");

pub(super) fn messages_statement(mode: &str) -> Option<&'static str> {
    match mode {
        "task" => Some(HISTORY_MESSAGES_TASK),
        "triage" => Some(HISTORY_MESSAGES_TRIAGE),
        "epic" => Some(HISTORY_MESSAGES_EPIC),
        "conversation" => Some(HISTORY_MESSAGES_CONVERSATION),
        _ => None,
    }
}
