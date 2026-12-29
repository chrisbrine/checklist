//! Complete CL-1006 SQL inventory and shared seeding helpers for `cl1006_batch_and_keyset`.

use checklist_store_communication::records::{
    ACTIVE_DELIVERY_FIELDS, DELIVERY_FIELDS, MESSAGE_FIELDS, MESSAGE_JOINS, MESSAGE_SUBJECT,
    SUBJECT_JOINS,
};
use checklist_store_core::{BROKER_PROJECT_BINDING, Error};
use checklist_store_events::EventDraft;
use checklist_store_project_service::projects::{
    ContextNotice, HookFuture, PolicyChange, ProjectHooks, Projection,
};
use checklist_store_projects::{Actor, Fault};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use std::{fs, path::Path};

macro_rules! binds { ($q:expr, $($v:expr),+ $(,)?) => { $q$(.bind($v))+ }; }

pub(super) struct Cl1006Hooks;

fn ready_fut<'a, T: Send + 'a>(v: T) -> HookFuture<'a, T> {
    Box::pin(std::future::ready(v))
}

impl ProjectHooks for Cl1006Hooks {
    fn settings_changed(&self, _: &Value) -> Result<bool, Error> {
        Ok(false)
    }
    fn apply_settings<'a>(
        &'a self,
        _: &'a mut PgConnection,
        _: &'a str,
        _: &'a Value,
    ) -> HookFuture<'a, Result<(), Error>> {
        ready_fut(Ok(()))
    }
    fn apply_policy<'a>(
        &'a self,
        _: &'a mut PgConnection,
        _: PolicyChange<'a>,
        _: &'a mut Vec<EventDraft>,
    ) -> HookFuture<'a, Result<(), Fault>> {
        ready_fut(Ok(()))
    }
    fn queue_context_notice<'a>(
        &'a self,
        _: &'a mut PgConnection,
        _: &'a str,
        _: &'a Actor,
        _: &'a ContextNotice,
    ) -> HookFuture<'a, Result<(), Fault>> {
        ready_fut(Ok(()))
    }
    fn project_ticket<'a>(
        &'a self,
        _: &'a mut PgConnection,
        _: &'a str,
        _: &'a mut Value,
        _: Projection<'a>,
    ) -> HookFuture<'a, Result<(), Fault>> {
        ready_fut(Ok(()))
    }
}

const STANDALONE_SQL_FILES: &[&str] = &[
    "checklist-store-agent-service/src/my_work/sql/active_attempts.sql",
    "checklist-store-agent-service/src/my_work/sql/orchestrated_triages.sql",
    "checklist-store-agent-service/src/my_work/sql/pending_waits.sql",
    "checklist-store-agent-service/src/my_work/sql/outstanding_replies.sql",
    "checklist-store-core/src/resolve_tasks_many.sql",
    "checklist-store-identity-service/src/assembly/session_rows.sql",
    "checklist-store-media-authoring/src/lists/batch_records.sql",
    "checklist-store-retention-effects/src/retirement_safe_many.sql",
    "checklist-store-review-mutations/src/review/batches/claim_review_targets.sql",
    "checklist-store-review-mutations/src/review/batches/insert_members.sql",
    "checklist-store-review-mutations/src/review/batches/load_attempts.sql",
    "checklist-store-review-mutations/src/review/batches/prefetch_manifests.sql",
    "checklist-store-review-mutations/src/review/batches/prefetch_memberships.sql",
    "checklist-store-review-mutations/src/review/batches/prefetch_requests.sql",
    "checklist-store-review-mutations/src/review/findings/insert_findings.sql",
    "checklist-store-review-mutations/src/review/findings/insert_resolutions.sql",
    "checklist-store-review-mutations/src/review/findings/load_many.sql",
    "checklist-store-review-mutations/src/review/findings/resolve_findings.sql",
    "checklist-store-review/src/external_many.sql",
    "checklist-store-review/src/external_many_lock.sql",
    "checklist-store-review/src/managed_many.sql",
    "checklist-store-review/src/managed_many_lock.sql",
    "checklist-store-routing/src/routing/task_holders_many.sql",
    "checklist-store-tickets/src/mutations/bulk/memberships_many.sql",
    "checklist-store-tickets/src/mutations/bulk/progress_many.sql",
    "checklist-store-tickets/src/mutations/create/insert_links.sql",
    "checklist-store-workspace-people/src/agents_received.sql",
    "checklist-store-media-browser/src/sql/draft_readiness_batch.sql",
    "checklist-store-media-browser/src/sql/examples_predecessors.sql",
];

const INLINE_SQL: &[(&str, &str)] = &[
    (
        "admission/payload_parts_unnest",
        "INSERT INTO checklist.payload_parts(payload_id,ordinal,data) SELECT $1,u.ordinal,u.data FROM unnest($2::int4[],$3::bytea[]) AS u(ordinal,data)",
    ),
    (
        "communication/persist_deliveries_unnest",
        "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,recipient_generation,recipient_attempt_id,recipient_role,state,push_state,created_at,external_outcome,details) SELECT $1,u.id,1,$2,u.session,u.generation,u.attempt,u.role,'queued','unavailable',clock_timestamp(),'never_dispatched',jsonb_strip_nulls(jsonb_build_object('live_copy',true,'recipient_designation_id',u.desig,'label',u.label,'triage_id',u.triage,'recipient_grant',u.grant_json)) FROM unnest($3::text[],$4::text[],$5::bigint[],$6::text[],$7::text[],$8::uuid[],$9::text[],$10::text[],$11::jsonb[]) AS u(id,session,generation,attempt,role,desig,label,triage,grant_json) ON CONFLICT (project_id,message_id,recipient_session_id,recipient_generation) WHERE details @> '{\"live_copy\":true}' DO NOTHING RETURNING id::text",
    ),
    (
        "communication/send_validate_media",
        "SELECT u.block FROM unnest($3::text[],$4::text[],$5::bytea[]) WITH ORDINALITY AS u(block,att,digest,ord) LEFT JOIN checklist.attachments a ON a.project_id=$1 AND a.task_id=$2 AND a.id=u.att AND a.sha256=u.digest WHERE a.id IS NULL ORDER BY u.ord LIMIT 1",
    ),
    (
        "communication/transfer_unread_recoveries",
        "SELECT d.recipient_session_id::text,d.recipient_generation::bigint,max(m.id::text) FROM checklist.messages m JOIN checklist.deliveries d ON d.project_id=m.project_id AND d.message_id=m.id JOIN unnest($4::text[],$5::bigint[]) AS u(session_id,generation) ON d.recipient_session_id=u.session_id AND d.recipient_generation=u.generation WHERE m.project_id=$1 AND m.task_id=$2 AND m.author_session_id=$3 AND m.details->>'takeover_kind'='same_holder_recovery' AND d.state='queued' GROUP BY d.recipient_session_id,d.recipient_generation",
    ),
    (
        "communication/mentions_visible_tickets",
        "SELECT id::text FROM checklist.tickets WHERE project_id=$1 AND id=ANY($2::text[]) AND NOT purged AND NOT trashed",
    ),
    (
        "routing/designated_candidates",
        "SELECT d.session_id::text FROM checklist.orchestrator_head h JOIN checklist.orchestrator_designations d ON d.id=h.current_designation_id AND d.current WHERE d.session_id=ANY($1::text[])",
    ),
    (
        "review/workspace_grants_many",
        "SELECT w.id::text,w.root_fingerprint::bytea FROM checklist.workspace_grants w WHERE w.project_id=$1 AND w.id=ANY($2::text[]) AND w.revoked_at IS NULL",
    ),
    (
        "review-mutations/active_attempt_tasks",
        "SELECT DISTINCT task_id::text FROM checklist.attempts WHERE project_id=$1 AND task_id=ANY($2::text[]) AND state='active'",
    ),
    (
        "tickets/bulk_triage_lookup",
        "SELECT id::text,archived FROM checklist.triages WHERE project_id=$1 AND id=ANY($2::text[])",
    ),
    (
        "tickets/create_links_targets",
        "SELECT id::text FROM checklist.tickets WHERE project_id=$1 AND id=ANY($2::text[]) AND NOT purged",
    ),
    (
        "tickets/relations_prerequisites_many",
        "SELECT source_task_id::text,edge,target_id,key,title,revision,category,status,purged,archived,trashed,disposition FROM (SELECT r.source_task_id,r.details || jsonb_strip_nulls(jsonb_build_object('id',r.id,'project_id',r.project_id,'revision',r.revision,'source_task_id',r.source_task_id,'target_task_id',CASE WHEN r.state<>'unresolved' AND r.details->>'original_target_task_id' IS NULL THEN r.target_task_id END,'relation',r.relation,'required',r.required,'state',r.state,'created_at',r.created_at)) AS edge,t.id::text AS target_id,t.key,t.title,t.revision::bigint AS revision,s.category,s.name AS status,t.purged,t.archived,t.trashed,t.details->>'disposition' AS disposition,row_number() OVER (PARTITION BY r.source_task_id ORDER BY r.created_at NULLS FIRST,r.id) AS rn FROM checklist.relations r LEFT JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.target_task_id AND r.state<>'unresolved' LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id WHERE r.project_id=$1 AND r.source_task_id=ANY($2::text[]) AND r.state<>'removed' AND r.relation='depends_on') ranked WHERE rn<=1001 ORDER BY source_task_id,rn",
    ),
    (
        "tickets/relations_canonical_many",
        "WITH RECURSIVE route(origin,id,next) AS (SELECT id,id,details->>'duplicate_of_task_id' FROM checklist.tickets WHERE project_id=$1 AND id=ANY($2::text[]) UNION SELECT r.origin,t.id,t.details->>'duplicate_of_task_id' FROM route r JOIN checklist.tickets t ON t.project_id=$1 AND t.id=r.next) SELECT origin::text,id::text FROM route WHERE next IS NULL",
    ),
    (
        "tickets/relations_union_list",
        "WITH matched AS (SELECT r.* FROM checklist.relations r WHERE r.project_id=$1 AND r.source_task_id=$2 AND r.state<>'removed' UNION ALL SELECT r.* FROM checklist.relations r WHERE r.project_id=$1 AND r.target_task_id=$2 AND r.source_task_id IS DISTINCT FROM $2 AND r.state<>'removed') SELECT r.id FROM matched r ORDER BY r.created_at NULLS FIRST,r.id LIMIT 1001",
    ),
];

fn read_sql(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join("server/crates").join(rel))
        .unwrap_or_else(|e| panic!("{rel}: {e}"))
}

pub(super) fn all_cl1006_queries(root: &Path) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = STANDALONE_SQL_FILES
        .iter()
        .map(|p| ((*p).into(), read_sql(root, p)))
        .collect();
    out.extend(assemble_templated(root));
    out.extend(INLINE_SQL.iter().map(|(k, v)| ((*k).into(), (*v).into())));
    out
}

fn assemble_templated(root: &Path) -> Vec<(String, String)> {
    let mw = |f: &str| {
        let p = format!("checklist-store-agent-service/src/my_work/sql/{f}");
        format!("({})", read_sql(root, &p))
    };
    let parts = [
        "answered_requests.sql",
        "blocked_coworkers.sql",
        "returned_reviews.sql",
        "failed_cleanups.sql",
        "planned_assignments.sql",
        "eligible_reviews.sql",
        "eligible_suggestions.sql",
    ];
    let queue = format!(
        "SELECT section,k_prio,k_int,k_ts,k_str,k_id,item FROM ({}) s",
        parts.map(mw).join(" UNION ALL ")
    );
    let items = format!(
        "{}{}",
        read_sql(root, "checklist-store-media-browser/src/sql/items_base.sql"),
        read_sql(root, "checklist-store-media-browser/src/sql/items_list.sql")
    );
    let rec = read_sql(
        root,
        "checklist-store-communication-service/src/communication/reads/inbox_recipient.sql",
    );
    let pending = read_sql(
        root,
        "checklist-store-communication-service/src/communication/reads/pending_notes.sql",
    )
    .replace("{INBOX_RECIPIENT}", &rec)
    .replace("{DIRECT}", "scope.project=ANY($4::text[])")
    .replace("{MESSAGE_SUBJECT}", MESSAGE_SUBJECT)
    .replace("{SUBJECT_JOINS}", SUBJECT_JOINS);
    let live = read_sql(
        root,
        "checklist-store-routing/src/routing/live_sessions_many.sql",
    )
    .replace("{binding}", BROKER_PROJECT_BINDING)
    .replace(
        "{lock}",
        "FOR SHARE OF s,i,b,sp,g,bw,bwc,machine,im,pg_primary,mg_primary,mg",
    );
    let del_many = format!(
        "SELECT d.id::text,{DELIVERY_FIELDS} || {ACTIVE_DELIVERY_FIELDS} \
         FROM checklist.deliveries d WHERE d.project_id=$1 AND d.id=ANY($2::text[])"
    );
    vec![
        ("my_work/QUEUE_SECTIONS_SQL".into(), queue),
        ("media-browser/items_list.sql".into(), items),
        ("communication-service/pending_notes.sql".into(), pending),
        (
            "communication-service/inbox_sql".into(),
            build_inbox_sql(&rec),
        ),
        ("routing/live_sessions_many.sql".into(), live),
        ("communication/records_deliveries_many".into(), del_many),
    ]
}

fn build_inbox_sql(rec: &str) -> String {
    let inbox_rec = rec.replace("{DIRECT}", "scope.project=ANY($4)");
    let joins = MESSAGE_JOINS.replace("{SUBJECT_JOINS}", SUBJECT_JOINS);
    format!(
        "WITH selected AS MATERIALIZED (SELECT scope.ord, candidate.* FROM (\
         SELECT project, ord FROM unnest($1::text[]) WITH ORDINALITY AS u(project, ord) \
         WHERE NOT $11 OR ord >= $12) AS scope \
         CROSS JOIN LATERAL (SELECT d.storage_order,d.id,d.project_id,\
         COALESCE(d.details->'canonical_record_invalid'='true'::jsonb,false) OR COALESCE(m.details->'canonical_record_invalid'='true'::jsonb,false) AS malformed,\
         octet_length(m.body)::bigint+COALESCE(octet_length(m.content_source),0)>$9 AS oversized \
         FROM checklist.deliveries d JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id \
         LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id \
         WHERE d.project_id=scope.project AND d.recipient_session_id=$2 AND d.recipient_generation=$3 \
         AND d.storage_order > CASE WHEN $11 AND scope.ord > $12 THEN 0::bigint ELSE $7 END \
         AND d.state IN ('queued','acknowledged','addressed') \
         AND ($10::text IS NULL OR d.recipient_attempt_id=$10) AND ({inbox_rec}) \
         ORDER BY d.storage_order LIMIT $8) AS candidate \
         ORDER BY CASE WHEN $11 THEN scope.ord ELSE 0 END, candidate.storage_order LIMIT $8) \
         SELECT selected.ord::bigint AS project_ord, selected.storage_order,\
         CASE WHEN NOT selected.malformed AND NOT selected.oversized THEN {DELIVERY_FIELDS} || {ACTIVE_DELIVERY_FIELDS} END AS delivery,\
         CASE WHEN NOT selected.malformed AND NOT selected.oversized THEN {MESSAGE_FIELDS} || {MESSAGE_SUBJECT} END AS message,\
         CASE WHEN NOT selected.malformed AND NOT selected.oversized THEN m.content_source END AS content_source,\
         selected.malformed,selected.oversized FROM selected \
         JOIN checklist.deliveries d ON d.project_id=selected.project_id AND d.id=selected.id \
         JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id {joins} \
         ORDER BY CASE WHEN $11 THEN selected.ord ELSE 0 END, selected.storage_order"
    )
}

pub(super) async fn seed_project(pool: &PgPool, pid: &str, prefix: &str) {
    let q = sqlx::query(
        "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,policy_revision,\
         taxonomy_revision,settings_revision,context_revision,closed_days,next_ticket_number,\
         next_epic_number,next_triage_number,archived) VALUES($1,1,$1,$2,'allowed',1,1,1,1,30,1,1,1,false) \
         ON CONFLICT (id) DO NOTHING",
    );
    binds!(q, pid, prefix).execute(pool).await.unwrap();
    for sql in [
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1) ON CONFLICT DO NOTHING",
        "INSERT INTO checklist.project_removal_fences(project_id) VALUES($1) ON CONFLICT DO NOTHING",
    ] {
        sqlx::query(sql).bind(pid).execute(pool).await.unwrap();
    }
}

pub(super) async fn seed_statuses(pool: &PgPool, pid: &str) -> (String, String, String) {
    let (todo, ip, epic) = (
        format!("st-todo-{pid}"),
        format!("st-ip-{pid}"),
        format!("ep-cl1006-{pid}"),
    );
    let sql = "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order) \
               VALUES($1,$2,1,$3,$4,$5) ON CONFLICT DO NOTHING";
    for (id, name, cat, ord) in [
        (&todo, "Todo", "queued", 1i32),
        (&ip, "In progress", "in_progress", 2i32),
    ] {
        binds!(sqlx::query(sql), pid, id, name, cat, ord)
            .execute(pool)
            .await
            .unwrap();
    }
    let e_sql = "INSERT INTO checklist.epics(project_id,id,key,revision,name) \
                 VALUES($1,$2,$3,1,'CL-1006 Epic') ON CONFLICT DO NOTHING";
    binds!(sqlx::query(e_sql), pid, &epic, "ID-E1")
        .execute(pool)
        .await
        .unwrap();
    (todo, ip, epic)
}
