//! Indexed PostgreSQL queries for ticket closeout obligations (CL-326).

use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub(super) type NoteRow = (String, String, Value, String);
pub(super) type SessionAct = (bool, bool, bool, bool, bool);
type RawNotice = (Value, Option<String>, Option<String>, Option<String>);
type RawNote = (String, String, Value, String, String, String);

#[derive(sqlx::FromRow)]
pub(super) struct SessionRow {
    pub session_id: String,
    pub provider: String,
    pub machine_id: Option<String>,
    pub native_conversation_id: Option<String>,
    pub native_subagent_id: Option<String>,
    pub ended: bool,
    pub closure_confirmed: bool,
    pub is_owner: bool,
    pub is_orchestrator: bool,
}

const EVIDENCE_SQL: &str = "SELECT jsonb_build_object('kind','attachment','id',id,'name',name,'mode',mode,'availability',availability,'reason','Attachment is not available ('||availability||').') FROM (SELECT id, name, mode, availability FROM checklist.attachments WHERE project_id=$1 AND task_id=$2 AND NOT unlinked AND availability NOT IN ('available','original_cleaned','cleaned') ORDER BY created_at ASC, id ASC LIMIT 50) a UNION ALL SELECT jsonb_build_object('kind','upload','id',id,'name',display_name,'state',state,'expires_at',to_char(expires_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),'resolution',CASE WHEN state='reserved' THEN 'issuer_commit' ELSE 'service_reconciliation' END,'reason',CASE WHEN state='reserved' THEN 'Upload is reserved; its issuer commits it before expires_at, or it lapses.' ELSE 'Upload commit did not finish ('||state||'); the service settles it after the interruption.' END) FROM (SELECT u.id::text AS id, u.state, u.expires_at, o.display_name FROM checklist.objects o JOIN checklist.uploads u ON u.object_id=o.id WHERE o.project_id=$1 AND o.ticket_id=$2 AND (u.state IN ('copying','copy_dispatched') OR (u.state='reserved' AND u.expires_at > clock_timestamp())) ORDER BY o.kind ASC, o.id ASC, u.id ASC LIMIT 50) u UNION ALL SELECT jsonb_build_object('kind','source_execution','id',id,'state',state,'label',label,'reason','Source execution is still active or stop-unverified ('||state||').') FROM (SELECT id, COALESCE(state,'') AS state, COALESCE(details->>'label',details->>'command','') AS label FROM checklist.workflow_records WHERE project_id=$1 AND family='source_execution' AND task_id=$2 AND (state IN ('queued','running','interrupted') OR details->'process_stop_unverified'='true'::jsonb) ORDER BY created_at ASC, id ASC LIMIT 50) s";
const DISP_SQL: &str = "SELECT COALESCE(details->'wait_ids','[]'::jsonb), COALESCE(details->>'event_kind','') FROM checklist.workflow_records WHERE project_id=$1 AND family='wait_notice_dispatch' AND parent_id=$2";
const NOTICES_SQL: &str = "SELECT jsonb_build_object('kind','dependent_ticket','task_id',id,'key',key,'title',title,'required',required,'status_category',category,'reason',CASE WHEN $3 THEN 'Dependent ticket may be unblocked by completion.' ELSE 'Dependent ticket is affected by cancellation.' END), NULL::text, NULL::text, NULL::text FROM (SELECT t.id, t.key, t.title, COALESCE(r.required,true) AS required, s.category FROM checklist.relations r JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.source_task_id JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id WHERE r.project_id=$1 AND r.target_task_id=$2 AND r.relation='depends_on' AND r.state='active' AND NOT t.purged AND NOT t.trashed AND NOT t.archived AND s.category NOT IN ('done','completed','canceled','cancelled') ORDER BY t.key ASC, t.id ASC LIMIT 50) d UNION ALL SELECT jsonb_build_object('kind',CASE WHEN resp IN ('pending','partially_answered') THEN 'expected_reply_open' ELSE 'delivery_unacknowledged' END,'message_id',id,'excerpt',excerpt,'expected_response_state',resp,'pending_deliveries',pending), id::text, lo, hi FROM (SELECT m.id, left(m.body, 200) AS excerpt, m.details->'expected_response'->>'state' AS resp, (SELECT count(*)::bigint FROM checklist.deliveries d WHERE d.project_id=$1 AND d.message_id=m.id AND d.state='queued' AND d.acknowledged_at IS NULL) AS pending, to_char((m.created_at - interval '1 hour') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS lo, to_char((m.created_at + interval '1 hour') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS hi FROM checklist.messages m WHERE m.project_id=$1 AND m.task_id=$2 AND m.conversation_id IS NULL AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb, false) AND (m.details->'expected_response'->>'state' IN ('pending','partially_answered') OR EXISTS (SELECT 1 FROM checklist.deliveries d WHERE d.project_id=$1 AND d.message_id=m.id AND d.state='queued' AND d.acknowledged_at IS NULL)) ORDER BY m.created_at DESC, m.id DESC LIMIT 50) m";
const NOTES_SQL: &str = "SELECT m.id::text, left(m.body, 500), m.details, to_char(m.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), to_char((m.created_at - interval '1 hour') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'), to_char((m.created_at + interval '1 hour') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') FROM checklist.messages m WHERE m.project_id=$1 AND m.task_id=$2 AND m.conversation_id IS NULL AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb, false) AND (m.details ? 'closeout_step' OR m.details->>'purpose'='closeout' OR m.details->'structured'->>'purpose'='closeout' OR left(ltrim(m.body), 16) ILIKE '[closeout]%' OR left(ltrim(m.body), 16) ILIKE 'closeout:%') ORDER BY m.created_at DESC, m.id DESC LIMIT 50";
const CAND_SQL: &str = "SELECT DISTINCT session_id::text FROM (SELECT a.session_id FROM checklist.attempts a WHERE a.project_id=$1 AND a.task_id=$2 AND a.session_id IS NOT NULL UNION SELECT w.parent_id AS session_id FROM checklist.workflow_records w WHERE w.project_id=$1 AND w.family='task_session' AND w.task_id=$2 AND w.parent_id IS NOT NULL) c ORDER BY 1 LIMIT 50";
const SESS_SQL: &str = "SELECT s.id::text AS session_id, s.provider AS provider, s.machine_id::text AS machine_id, s.native_conversation_id::text AS native_conversation_id, s.native_subagent_id::text AS native_subagent_id, (s.ended_at IS NOT NULL) AS ended, COALESCE(s.details->>'native_closure_ref' IS NOT NULL OR s.details->>'native_closure_state' IN ('released','confirmed'), false) AS closure_confirmed, COALESCE(s.details->'owner_started'='true'::jsonb OR lower(s.provider) IN ('owner','human') OR ib.kind IN ('owner_device','browser_reader') OR s.principal='owner' OR s.principal LIKE 'owner:%' OR s.details->>'origin'='human_ui', false) AS is_owner, (EXISTS (SELECT 1 FROM checklist.triage_orchestrations o WHERE o.project_id=$2 AND o.session_id=s.id AND o.ended_at IS NULL) OR EXISTS (SELECT 1 FROM checklist.session_projects sp JOIN checklist.triage_orchestrations o ON o.project_id=sp.project_id AND o.session_id=sp.session_id AND o.ended_at IS NULL WHERE sp.session_id=s.id) OR EXISTS (SELECT 1 FROM checklist.orchestrator_designations od WHERE od.current AND od.session_id=s.id)) AS is_orchestrator FROM checklist.sessions s LEFT JOIN checklist.issuer_bindings ib ON ib.id=s.id WHERE s.id=ANY($1::text[]) ORDER BY s.id ASC";
const OTHER_ATT_SQL: &str = "SELECT a.session_id::text, COALESCE(bool_or(a.state='active'), false), COALESCE(bool_or(NOT t.purged AND NOT t.trashed AND NOT t.archived AND COALESCE(st.category,'') NOT IN ('done','completed','canceled','cancelled')), false) FROM checklist.attempts a JOIN checklist.tickets t ON t.project_id=a.project_id AND t.id=a.task_id LEFT JOIN checklist.statuses st ON st.project_id=t.project_id AND st.id=t.status_id WHERE a.session_id=ANY($1::text[]) AND NOT (a.project_id=$2 AND a.task_id=$3) GROUP BY a.session_id";
const LINKS_SQL: &str = "SELECT session_id::text, COALESCE(bool_or(is_open), false) FROM (SELECT w.parent_id AS session_id, (NOT t.purged AND NOT t.trashed AND NOT t.archived AND COALESCE(st.category,'') NOT IN ('done','completed','canceled','cancelled')) AS is_open FROM checklist.workflow_records w JOIN checklist.tickets t ON t.project_id=w.project_id AND t.id=w.task_id LEFT JOIN checklist.statuses st ON st.project_id=t.project_id AND st.id=t.status_id WHERE w.project_id=$2 AND w.family='task_session' AND w.parent_id=ANY($1::text[]) AND w.task_id IS NOT NULL AND w.task_id<>$3 UNION ALL SELECT w.parent_id AS session_id, (NOT t.purged AND NOT t.trashed AND NOT t.archived AND COALESCE(st.category,'') NOT IN ('done','completed','canceled','cancelled')) AS is_open FROM checklist.session_projects sp JOIN checklist.workflow_records w ON w.project_id=sp.project_id AND w.family='task_session' AND w.parent_id=sp.session_id JOIN checklist.tickets t ON t.project_id=w.project_id AND t.id=w.task_id LEFT JOIN checklist.statuses st ON st.project_id=t.project_id AND st.id=t.status_id WHERE sp.session_id=ANY($1::text[]) AND sp.project_id<>$2 AND w.task_id IS NOT NULL) other_links GROUP BY session_id";
const SHARED_SQL: &str = "WITH shared AS (SELECT s1.id AS session_id, (s2.id<>s1.id) AS is_other, (s1.native_subagent_id IS NULL AND EXISTS (SELECT 1 FROM checklist.attempts a WHERE a.session_id=s2.id AND a.state='active' AND NOT (a.project_id=$2 AND a.task_id=$3))) AS has_live FROM checklist.sessions s1 JOIN checklist.sessions s2 ON s2.machine_id=s1.machine_id AND s2.provider=s1.provider AND s2.native_installation IS NOT DISTINCT FROM s1.native_installation AND s2.native_conversation_id=s1.native_conversation_id AND s2.machine_id IS NOT NULL AND s2.native_conversation_id IS NOT NULL WHERE s1.id=ANY($1::text[]) AND s1.machine_id IS NOT NULL AND s1.native_conversation_id IS NOT NULL) SELECT session_id::text, COALESCE(bool_or(is_other),false), COALESCE(bool_or(has_live),false) FROM shared GROUP BY session_id";

pub(super) async fn load_evidence(
    db: &mut PgConnection,
    (p, t): (&str, &str),
) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(EVIDENCE_SQL)
        .bind(p)
        .bind(t)
        .fetch_all(db)
        .await?)
}

pub(super) async fn load_notice_data(
    db: &mut PgConnection, (p, t): (&str, &str), is_done: bool, viewer_session: Option<&str>,
) -> Result<(BTreeSet<(String, String)>, Vec<Value>, Vec<NoteRow>), Error> {
    let dr: Vec<(Value, String)> = sqlx::query_as(DISP_SQL).bind(p).bind(t).fetch_all(&mut *db).await?;
    let mut disp = BTreeSet::new();
    for (ids, ev) in dr {
        for wid in ids.as_array().into_iter().flatten().filter_map(Value::as_str) {
            disp.insert((wid.to_owned(), ev.clone()));
        }
    }
    let raw_notices: Vec<RawNotice> =
        sqlx::query_as(NOTICES_SQL).bind(p).bind(t).bind(is_done).fetch_all(&mut *db).await?;
    let raw_notes: Vec<RawNote> =
        sqlx::query_as(NOTES_SQL).bind(p).bind(t).fetch_all(&mut *db).await?;
    let mut windows: Vec<(String, String, String)> = raw_notices.iter()
        .filter_map(|(_, id, lo, hi)| Some((id.clone()?, lo.clone()?, hi.clone()?))).collect();
    windows.extend(raw_notes.iter().map(|(id, _, _, _, lo, hi)| (id.clone(), lo.clone(), hi.clone())));
    let hidden = crate::checkpoint::hidden_message_ids(db, p, viewer_session.is_none(), viewer_session.unwrap_or(""), &windows).await?;
    let notices = raw_notices.into_iter().filter(|(_, id, _, _)| id.as_deref().is_none_or(|m| !hidden.contains(m))).map(|(v, ..)| v).collect();
    let notes = raw_notes.into_iter().filter(|(id, ..)| !hidden.contains(id)).map(|(id, b, d, ts, ..)| (id, b, d, ts)).collect();
    Ok((disp, notices, notes))
}

pub(super) async fn load_candidate_sessions(
    db: &mut PgConnection,
    (p, t): (&str, &str),
) -> Result<(Vec<SessionRow>, BTreeMap<String, SessionAct>), Error> {
    let ids: Vec<String> = sqlx::query_scalar(CAND_SQL)
        .bind(p)
        .bind(t)
        .fetch_all(&mut *db)
        .await?;
    if ids.is_empty() {
        return Ok((Vec::new(), BTreeMap::new()));
    }
    let rows = sqlx::query_as(SESS_SQL)
        .bind(&ids)
        .bind(p)
        .fetch_all(&mut *db)
        .await?;
    let other: Vec<(String, bool, bool)> = sqlx::query_as(OTHER_ATT_SQL)
        .bind(&ids)
        .bind(p)
        .bind(t)
        .fetch_all(&mut *db)
        .await?;
    let mut act: BTreeMap<String, SessionAct> = other
        .into_iter()
        .map(|(s, l, o)| (s, (l, o, true, false, false)))
        .collect();
    let linked: Vec<(String, bool)> = sqlx::query_as(LINKS_SQL)
        .bind(&ids)
        .bind(p)
        .bind(t)
        .fetch_all(&mut *db)
        .await?;
    for (sid, open) in linked {
        let e = act.entry(sid).or_default();
        e.1 |= open;
        e.2 = true;
    }
    let shared: Vec<(String, bool, bool)> = sqlx::query_as(SHARED_SQL)
        .bind(&ids)
        .bind(p)
        .bind(t)
        .fetch_all(db)
        .await?;
    for (sid, sh, live) in shared {
        let e = act.entry(sid).or_default();
        (e.3, e.4) = (sh, live);
    }
    Ok((rows, act))
}
