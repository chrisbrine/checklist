WITH visible_messages AS NOT MATERIALIZED ({visible_messages}),
records(family, record_id, occurred, data) AS (
    SELECT 'attempts', id, coalesce(started_at, '-infinity'), jsonb_build_object(
        'session_id', session_id, 'principal', principal, 'phase', phase, 'state', state,
        'parent_attempt_id', parent_attempt_id, 'review_request_id', review_request_id,
        'manifest_id', manifest_id, 'gate', gate, 'policy_revision', policy_revision,
        'started_at', started_at, 'ended_at', ended_at, 'revision', revision,
        'last_checkpoint', details->'last_checkpoint', 'progress', details->'progress',
        'reason', details->'reason', 'final_report', details->'final_report')
    FROM checklist.attempts WHERE project_id=$1 AND task_id=$2
    UNION ALL
    SELECT 'manifests', id, created_at, jsonb_build_object(
        'attempt_id', attempt_id, 'digest', encode(digest,'hex'), 'revision', revision,
        'acceptance_revision', acceptance_revision, 'policy_revision', policy_revision,
        'author_principal', details->'author_principal', 'author_session_id', details->'author_session_id',
        'required_gates', details->'required_gates') || CASE WHEN $3::text IS NULL
        THEN jsonb_build_object('evidence',details->'evidence','inspection_snapshots',details->'inspection_snapshots')
        ELSE '{}'::jsonb END
    FROM checklist.manifests WHERE project_id=$1 AND task_id=$2
    UNION ALL
    SELECT 'review_requests', id, created_at, jsonb_build_object(
        'manifest_id', manifest_id, 'gate', gate, 'state', state, 'revision', revision,
        'supersedes_request_id', prior_request_id, 'closed_at', closed_at,
        'reviewer_session_id', details->'reviewer_session_id', 'reason', details->'reason',
        'evidence_request', details->'evidence_request')
    FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2
    UNION ALL
    SELECT 'reviews', r.id, r.created_at, jsonb_build_object(
        'manifest_id', r.manifest_id, 'review_request_id', r.review_request_id, 'actor', r.actor,
        'gate', r.gate, 'verdict', r.verdict, 'revision', r.revision, 'supersedes_verdict_id', r.supersedes_verdict_id,
        'actor_session_id', r.details->'actor_session_id', 'review_attempt_id', a.id,
        'review_assessment', r.details->'review_assessment', 'checks', r.details->'checks',
        'review_requirement_snapshot', r.details->'review_requirement_snapshot',
        'reason', r.details->'reason', 'check', r.details->'check', 'blocked_on', r.details->'blocked_on',
        'final_report', a.details->'final_report', 'evidence_refs', reports.targets)
    FROM checklist.reviews r
    LEFT JOIN checklist.attempts a ON (a.project_id, a.task_id, a.review_request_id, a.manifest_id, a.gate)
        =(r.project_id, r.task_id, r.review_request_id, r.manifest_id, r.gate)
        AND a.id=r.details->>'review_attempt_id' AND a.principal=r.actor
    CROSS JOIN LATERAL (
        SELECT coalesce(jsonb_agg(target ORDER BY id),'[]'::jsonb) AS targets FROM (
            SELECT artifact.id,jsonb_build_object('artifact_id',artifact.id,'project_id',artifact.project_id,'task_id',artifact.task_id,
                'attachment_revision',artifact.revision,'object_version',o.object_version,'sha256',encode(o.sha256,'hex'),
                'size',o.size,'name',left(o.display_name,256),'mode',artifact.mode,'availability',o.state) AS target
            FROM checklist.attachments artifact
            JOIN checklist.object_references ref ON (ref.project_id,ref.ticket_id,ref.ref_id)=(artifact.project_id,artifact.task_id,artifact.id)
                AND ref.ref_kind='attachment' AND ref.representation='original'
                AND (NOT ref.active OR artifact.availability='available')
            JOIN checklist.objects o ON (o.project_id,o.ticket_id,o.id)=(ref.project_id,ref.ticket_id,ref.object_id)
                AND o.id = CASE WHEN pg_input_is_valid(artifact.details->>'review_object_id','uuid')
                    AND (artifact.details->>'review_object_id') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                    THEN (artifact.details->>'review_object_id')::uuid END
                AND o.bucket_role='managed' AND o.state='available'
                AND o.provider_version IS NULL
            WHERE $3::text IS NULL AND (artifact.project_id,artifact.task_id)=(r.project_id,r.task_id) AND artifact.mode='managed' AND NOT artifact.unlinked
                AND (artifact.details->>'review_attempt_id',artifact.details->>'review_request_id',artifact.details->>'target_manifest_id')
                    =(a.id,r.review_request_id,r.manifest_id)
                AND artifact.details->>'evidence_class'='reviewer_report' AND artifact.details->>'author'=r.actor
                AND artifact.details->>'author_session_id'=r.details->>'actor_session_id'
                AND artifact.details->>'author_installation'=a.details->>'installation'
                AND a.phase='review' AND a.session_id=r.details->>'actor_session_id'
                AND o.created_at<=r.created_at
                AND NOT EXISTS (SELECT FROM checklist.object_references alternative
                    JOIN checklist.objects competing ON competing.id=alternative.object_id
                    WHERE (alternative.project_id,alternative.ticket_id,alternative.ref_id,
                           alternative.ref_kind,alternative.representation)
                        =(ref.project_id,ref.ticket_id,ref.ref_id,ref.ref_kind,ref.representation)
                        AND competing.object_version=o.object_version AND competing.id<>o.id)
            ORDER BY artifact.id LIMIT 20
        ) retained
    ) reports
    WHERE r.project_id=$1 AND r.task_id=$2
    UNION ALL
    SELECT 'findings', id, created_at, jsonb_build_object(
        'gate', gate, 'severity', severity, 'state', state, 'revision', revision,
        'first_review_id', first_review_id, 'latest_resolution_id', latest_resolution_id,
        'description', details->'description', 'manifest_id', details->'manifest_id',
        'evidence_refs', details->'evidence_refs', 'cause_id', details->'cause_id',
        'resolved_on_manifest_id', details->'resolved_on_manifest_id')
    FROM checklist.findings WHERE project_id=$1 AND task_id=$2
    UNION ALL
    SELECT 'checkpoints', w.id, w.created_at, jsonb_build_object(
        'attempt_id', a.id, 'actor', w.actor, 'revision', w.revision, 'progress', w.details->'progress',
        'waiting_for_resource', w.details->'waiting_for_resource')
    FROM checklist.workflow_records w
    JOIN checklist.attempts a ON (a.project_id, a.task_id, a.id)=(w.project_id, w.task_id, w.parent_id)
    WHERE w.project_id=$1 AND w.task_id=$2 AND w.family='checkpoint'
    UNION ALL
    SELECT 'finding_resolutions', w.id, w.created_at, jsonb_build_object(
        'finding_id', f.id, 'actor', w.actor, 'revision', w.revision, 'disposition', w.state,
        'manifest_id', w.details->'manifest_id', 'reason', w.details->'reason',
        'waiver_kind', w.details->'waiver_kind', 'evidence_refs', w.details->'evidence_refs')
    FROM checklist.workflow_records w
    JOIN checklist.findings f ON (f.project_id, f.task_id, f.id)=(w.project_id, w.task_id, w.parent_id)
    WHERE w.project_id=$1 AND w.task_id=$2 AND w.family='finding_resolution'
    UNION ALL
    SELECT 'source_executions', id, created_at, jsonb_build_object(
        'attempt_id', parent_id, 'actor', actor, 'revision', revision, 'state', state)
    FROM checklist.workflow_records WHERE project_id=$1 AND task_id=$2 AND family='source_execution'
    UNION ALL
    SELECT 'human_requests', r.id, r.created_at, jsonb_build_object(
        'state', r.state, 'revision', r.revision, 'form_revision', r.form_revision,
        'title', r.form->'title', 'blocking', r.blocking, 'requester_display', r.requester_label,
        'latest_response_id', (SELECT s.id FROM checklist.request_responses s
            WHERE s.project_id=r.project_id AND s.request_id=r.id ORDER BY s.created_at DESC,s.id DESC LIMIT 1))
    FROM checklist.human_requests r WHERE r.project_id=$1 AND r.task_id=$2
{worker_records}
), normalized AS MATERIALIZED (
    -- Worker history and attachment reads exclude trashed tickets; so does
    -- a worker's records page.
    SELECT family,record_id,coalesce(occurred,'-infinity') AS occurred,data FROM records
    WHERE $3::text IS NULL OR EXISTS (SELECT FROM checklist.tickets t
        WHERE (t.project_id,t.id)=($1,$2) AND NOT t.trashed AND NOT t.purged)
), basis AS (
    SELECT encode(checklist.owner_inbox_digest(sha256(convert_to(
        jsonb_build_array(family,record_id,occurred,data->'revision',data->'evidence_refs')::text,
        'UTF8')) ORDER BY family,record_id),'hex') AS basis FROM normalized
)
SELECT basis.basis,family, record_id::text, occurred::text,
    data || jsonb_build_object('id', record_id, 'project_id', $1::text, 'task_id', $2::text,
        'created_at', CASE WHEN isfinite(occurred) THEN occurred END) AS data
FROM normalized CROSS JOIN basis
WHERE $4::text IS NULL OR (occurred, family, record_id) < ($4::timestamptz, $5::text, $6::text)
-- Order by the stored time, as the cursor predicate compares it. A bare
-- `occurred` names the occurred::text output column, whose collation order
-- puts an undated (-infinity) record first and strands the cursor (CL-766).
ORDER BY normalized.occurred DESC, normalized.family DESC, normalized.record_id DESC LIMIT $7
