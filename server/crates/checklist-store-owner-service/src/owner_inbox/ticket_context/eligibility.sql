WITH caller AS (
    SELECT a.session_id, a.session_generation, a.permission, a.roles, a.attested,
           a.owner_capabilities, a.agent, a.workspace, a.machine,
           s.principal, s.provider, s.native_installation AS installation,
           s.native_conversation_id AS conversation, s.native_subagent_id AS subagent,
           w.id AS workspace_id, w.revision AS workspace_revision, w.binding_scope AS domain,
           b.workspace_id AS primary_workspace_id, b.workspace_revision AS primary_workspace_revision,
           b.attestation->>'native_installation' AS primary_installation,
           b.attestation->>'binding_scope' AS primary_domain,
           (s.state IN ('active','connected') AND s.ended_at IS NULL
             AND s.native_installation IS NOT NULL AND s.native_conversation_id IS NOT NULL
             AND a.permission='write'
             AND EXISTS(SELECT 1 FROM checklist.session_projects sp
                 WHERE sp.project_id=$1 AND sp.session_id=$3
                   AND sp.status='active' AND sp.generation=s.authorization_generation
                   AND sp.workspace_id IS NOT DISTINCT FROM a.workspace_id)) AS has_write_binding
    FROM checklist.broker_project_access($3, $1) a
    JOIN checklist.sessions s ON s.id=a.session_id
    JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
    JOIN checklist.workspace_grants w ON w.id=COALESCE(a.workspace_id, b.workspace_id)
    LIMIT 1
), ticket AS (
    SELECT t.assigned_owner, t.details,
           CASE WHEN jsonb_typeof(t.details->'pending_policy_revision')='number'
                  AND (t.details->>'pending_policy_revision') ~ '^-?[0-9]+$'
                THEN (t.details->>'pending_policy_revision')::bigint END AS pending_policy_revision
    FROM checklist.tickets t WHERE t.project_id=$1 AND t.id=$2
), directions AS (
    SELECT m.id, m.revision, m.storage_order,
           EXISTS(SELECT 1 FROM checklist.direction_dispositions d
                  WHERE (d.project_id,d.task_id,d.direction_id)=(m.project_id,m.task_id,m.id)) AS addressed
    FROM checklist.messages m
    WHERE m.project_id=$1 AND m.task_id=$2
      AND m.origin='owner_verified' AND m.requires_action
      AND COALESCE((m.details->>'retracted')::boolean, false)=false
), blocking_findings AS (
    SELECT id, revision, created_at FROM checklist.findings
    WHERE project_id=$1 AND task_id=$2 AND state='open' AND severity<>'advice'
), current_manifest AS (
    SELECT m.id, m.attempt_id, m.acceptance_revision, encode(m.digest,'hex') AS digest_hex,
           COALESCE(m.details->'evidence','null'::jsonb) AS evidence,
           COALESCE(m.details->'required_gates','[]'::jsonb) AS required_gates,
           m.details->'policy_snapshot' AS policy_snapshot,
           {manifest_refs_valid} AS refs_valid
    FROM checklist.manifests m
    WHERE m.project_id=$1 AND m.task_id=$2 AND m.id=$5
), recorded_contributors AS (
    SELECT c.principal::text AS principal, c.session_id::text AS session, c.snapshot->>'installation' AS label
    FROM checklist.manifest_contributors c WHERE c.project_id=$1 AND c.manifest_id=$5
    UNION ALL
    SELECT a.principal::text, a.session_id::text, a.details->>'installation'
    FROM checklist.manifests m JOIN checklist.attempts a
      ON a.project_id=m.project_id AND a.task_id=m.task_id AND a.id=m.attempt_id
    WHERE m.project_id=$1 AND m.id=$5
    UNION ALL
    SELECT m.details->>'author_principal', m.details->>'author_session_id', m.details->>'author_installation'
    FROM checklist.manifests m WHERE m.project_id=$1 AND m.id=$5
), latest_requests AS (
    SELECT DISTINCT ON (gate) id, gate, state, details
    FROM checklist.review_requests
    WHERE project_id=$1 AND task_id=$2 AND manifest_id=$5
    ORDER BY gate, created_at DESC, id DESC
), accepted AS (
    SELECT v.id::text AS verdict_id
    FROM latest_requests q
    JOIN checklist.reviews v ON v.project_id=$1 AND v.task_id=$2
      AND v.manifest_id=$5 AND v.review_request_id=q.id AND v.gate=q.gate
      AND v.id=q.details->>'latest_verdict_id'
    JOIN current_manifest m ON true
    WHERE q.state='pass' AND v.verdict='pass' AND m.required_gates ? q.gate
      AND (q.gate<>'human_approval' OR EXISTS(
        SELECT 1 FROM checklist.request_responses rsp
        JOIN checklist.owner_proofs proof ON proof.challenge_id=rsp.proof_id
        JOIN checklist.human_requests h ON h.project_id=rsp.project_id AND h.id=rsp.request_id
        WHERE h.project_id=$1 AND h.task_id=$2 AND h.target_manifest_id=$5
          AND h.id=v.details->>'human_request_id' AND rsp.id=v.details->>'human_response_id'
          AND rsp.origin='owner_verified' AND proof.action='human_request_answer'
          AND proof.principal=v.actor
          AND proof.challenge_id = CASE WHEN pg_input_is_valid(v.details->>'owner_proof_id','uuid')
              AND (v.details->>'owner_proof_id') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
              THEN (v.details->>'owner_proof_id')::uuid END))
    ORDER BY q.gate
), descendants AS (
    WITH RECURSIVE tree AS (
        SELECT a.id FROM checklist.attempts a
        WHERE a.project_id=$1 AND a.task_id=$2 AND a.parent_attempt_id=$4 AND a.state='active'
        UNION
        SELECT child.id FROM tree JOIN checklist.attempts child
          ON child.parent_attempt_id=tree.id AND child.project_id=$1
         AND child.task_id=$2 AND child.state='active'
    )
    SELECT id FROM tree
), active_attempt AS (
    SELECT a.id, a.revision, a.phase, a.state, a.session_id, a.principal,
           a.authorization_generation, a.token_epoch, a.parent_attempt_id,
           a.review_request_id, a.manifest_id, a.gate, a.details,
           (a.token_verifier IS NOT NULL) AS has_claim_token,
           CASE WHEN jsonb_typeof(a.details->'pending_policy_revision')='number'
                  AND (a.details->>'pending_policy_revision') ~ '^-?[0-9]+$'
                THEN (a.details->>'pending_policy_revision')::bigint END AS pending_policy_revision,
           CASE WHEN jsonb_typeof(a.details->'pending_policy_checkpoint_revision')='number'
                  AND (a.details->>'pending_policy_checkpoint_revision') ~ '^-?[0-9]+$'
                THEN (a.details->>'pending_policy_checkpoint_revision')::bigint END AS pending_checkpoint_rev,
           COALESCE(a.authority_incarnation=i.incarnation AND a.authority_epoch=i.authority_epoch, false) AS same_store
    FROM checklist.attempts a CROSS JOIN checklist.installation i
    WHERE a.project_id=$1 AND a.task_id=$2 AND a.id=$4 AND a.state='active'
      AND a.parent_attempt_id IS NULL AND i.singleton
), draft_reviewer AS (
    SELECT s.id AS session_id, s.principal, s.provider, s.native_installation AS installation,
           s.native_conversation_id AS conversation, s.native_subagent_id AS subagent,
           a.session_generation, w.id AS workspace_id, w.revision AS workspace_revision,
           w.binding_scope AS domain,
           CASE WHEN b.attestation->'roles' ? 'worker'
             AND COALESCE(b.owner_capabilities, b.attestation->'capabilities')='["full"]'::jsonb
             AND a.agent='["full"]'::jsonb AND a.workspace='["full"]'::jsonb
             THEN (b.attestation->'roles') || '["reviewer","orchestrator"]'::jsonb
             ELSE b.attestation->'roles' END AS roles
    FROM active_attempt aa
    JOIN checklist.broker_project_access(aa.session_id, $1) a ON true
    JOIN checklist.sessions s ON s.id=a.session_id
    JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
    JOIN checklist.workspace_grants w ON w.id=COALESCE(a.workspace_id, b.workspace_id)
    WHERE aa.session_id IS NOT NULL AND a.permission='write'
      AND s.state IN ('active','connected') AND s.ended_at IS NULL
      AND s.native_installation IS NOT NULL AND s.native_conversation_id IS NOT NULL
      AND EXISTS(SELECT 1 FROM checklist.session_projects sp
          WHERE sp.project_id=$1 AND sp.session_id=aa.session_id
            AND sp.status='active' AND sp.generation=s.authorization_generation
            AND sp.workspace_id IS NOT DISTINCT FROM a.workspace_id)
    LIMIT 1
)
SELECT jsonb_build_object(
    'caller', (SELECT jsonb_build_object(
        'has_write_binding', c.has_write_binding, 'permission', c.permission,
        'roles', c.roles, 'attested', c.attested, 'owner_capabilities', c.owner_capabilities,
        'agent', c.agent, 'workspace', c.workspace, 'machine', c.machine,
        'provider', c.provider, 'principal', c.principal
    ) FROM caller c),
    'assigned_owner', COALESCE((SELECT t.assigned_owner FROM ticket t), false),
    'queued_status_exists', EXISTS(SELECT 1 FROM checklist.statuses WHERE project_id=$1 AND category='queued' AND NOT retired),
    'active_status_exists', EXISTS(SELECT 1 FROM checklist.statuses WHERE project_id=$1 AND category='active' AND NOT retired),
    'review_status_exists', EXISTS(SELECT 1 FROM checklist.statuses WHERE project_id=$1 AND category='review' AND NOT retired),
    'done_status_exists', EXISTS(SELECT 1 FROM checklist.statuses WHERE project_id=$1 AND category='done' AND NOT retired),
    'ticket_source_execution_active', EXISTS(
        SELECT 1 FROM checklist.workflow_records w
        WHERE w.project_id=$1 AND w.task_id=$2 AND w.family='source_execution'
          AND (w.state IN ('queued','running','interrupted') OR w.details->'process_stop_unverified'='true'::jsonb)),
    'retirement_safe', (
        NOT EXISTS(SELECT 1 FROM checklist.attempts WHERE project_id=$1 AND task_id=$2 AND state='active')
        AND NOT EXISTS(SELECT 1 FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2 AND state IN ('claimed','active','human_pending'))
        AND NOT EXISTS(SELECT 1 FROM checklist.workflow_records w
            WHERE (w.project_id=$1 OR w.project_id IS NULL) AND w.family='source_execution'
              AND COALESCE(w.task_id, w.details->>'task_id')=$2
              AND (COALESCE(w.state, w.details->>'state') IN ('queued','running','interrupted')
                   OR w.details->'process_stop_unverified'='true'::jsonb))),
    'direction_count', (SELECT count(*) FROM directions),
    'unresolved_direction_count', (SELECT count(*) FROM directions WHERE NOT addressed),
    'unresolved_directions', COALESCE((SELECT jsonb_agg(jsonb_build_object('id',id,'revision',revision) ORDER BY storage_order)
        FROM (SELECT id, revision, storage_order FROM directions WHERE NOT addressed ORDER BY storage_order LIMIT 5) rows), '[]'::jsonb),
    'blocking_request_count', (SELECT count(*) FROM checklist.human_requests
        WHERE project_id=$1 AND task_id=$2 AND blocking
          AND state NOT IN ('answered','resolved','canceled','cancelled','superseded')),
    'blocking_finding_count', (SELECT count(*) FROM blocking_findings),
    'blocking_findings', COALESCE((SELECT jsonb_agg(jsonb_build_object('id',id,'revision',revision) ORDER BY created_at,id)
        FROM (SELECT id, revision, created_at FROM blocking_findings ORDER BY created_at,id LIMIT 5) rows), '[]'::jsonb),
    'caller_orchestrates_ticket_triage', EXISTS(
        SELECT 1 FROM checklist.triage_memberships m
        JOIN checklist.triage_orchestrations o ON (o.project_id,o.triage_id)=(m.project_id,m.triage_id)
        JOIN caller c ON true
        WHERE m.project_id=$1 AND m.task_id=$2 AND m.exited_at IS NULL
          AND o.ended_at IS NULL AND o.state='active'
          AND o.session_id=$3 AND o.authorization_generation=c.session_generation),
    'caller_is_manifest_contributor', EXISTS(
        SELECT 1 FROM recorded_contributors r
        LEFT JOIN checklist.sessions rs ON rs.id=r.session
        JOIN caller c ON true
        WHERE r.principal=c.principal OR r.session=$3
          OR (c.conversation IS NOT NULL AND (
              (rs.native_conversation_id=c.conversation
               AND (rs.native_subagent_id IS NULL OR c.subagent IS NULL OR rs.native_subagent_id=c.subagent))
              OR right(r.label, length(c.conversation)+1)='/'||c.conversation))),
    'manifest', (SELECT jsonb_build_object(
        'id', m.id, 'acceptance_revision', m.acceptance_revision,
        'digest_hex', m.digest_hex, 'evidence', m.evidence,
        'required_gates', m.required_gates,
        'refs_valid', m.refs_valid,
        'accepted_verdict_ids', COALESCE((SELECT jsonb_agg(verdict_id) FROM accepted), '[]'::jsonb),
        'missing_request_gates', COALESCE((SELECT jsonb_agg(g.gate ORDER BY g.ord)
            FROM jsonb_array_elements_text(m.required_gates) WITH ORDINALITY AS g(gate, ord)
            WHERE NOT EXISTS(SELECT 1 FROM checklist.review_requests q
                WHERE q.project_id=$1 AND q.task_id=$2 AND q.manifest_id=m.id AND q.gate=g.gate)), '[]'::jsonb)
    ) FROM current_manifest m),
    'active_attempt', (SELECT jsonb_build_object(
        'id', aa.id, 'revision', aa.revision, 'phase', aa.phase,
        'owner_held', aa.session_id IS NULL,
        'holder_is_caller', (c.session_id IS NOT NULL AND aa.session_id=c.session_id AND aa.principal=c.principal),
        'bound_to_caller', (c.session_id IS NOT NULL AND aa.session_id=c.session_id
            AND aa.principal=c.principal AND aa.authorization_generation=c.session_generation
            AND aa.details->>'installation'=c.installation AND aa.details->>'execution_domain'=c.domain
            AND aa.details->>'workspace_id'=c.workspace_id
            AND aa.details->>'workspace_revision'=c.workspace_revision::text),
        'workspace_matches_caller', (c.session_id IS NOT NULL
            AND aa.details->>'workspace_id'=c.workspace_id
            AND aa.details->>'workspace_revision'=c.workspace_revision::text),
        'same_store', aa.same_store,
        'has_claim_token', aa.has_claim_token,
        'returned_from_review', (aa.details->'returned_from_review_id' IS NOT NULL
            AND aa.details->'returned_from_review_id'<>'null'::jsonb),
        'policy_authority_revoked', COALESCE(aa.details->'policy_authority_revoked'='true'::jsonb, false),
        'has_pending_policy', (aa.details->'pending_policy_revision' IS NOT NULL
            AND aa.details->'pending_policy_revision'<>'null'::jsonb),
        'pending_policy_revision', aa.pending_policy_revision,
        'policy_ack_eligible', (aa.has_claim_token AND aa.same_store
            AND c.session_id IS NOT NULL AND aa.session_id=c.session_id
            AND aa.principal=c.principal AND aa.authorization_generation=c.session_generation
            AND aa.details->>'workspace_id'=c.primary_workspace_id
            AND aa.details->>'workspace_revision'=c.primary_workspace_revision::text
            AND aa.details->>'installation'=c.primary_installation
            AND aa.details->>'execution_domain'=c.primary_domain
            AND NOT COALESCE(aa.details->'policy_authority_revoked'='true'::jsonb, false)
            AND aa.pending_policy_revision IS NOT NULL
            AND jsonb_typeof(aa.details->'pending_policy_snapshot')='object'
            AND (t.pending_policy_revision IS NULL OR t.pending_policy_revision=aa.pending_policy_revision)
            AND (t.details IS NULL OR NOT (t.details ? 'pending_policy_snapshot')
                 OR t.details->'pending_policy_snapshot'=aa.details->'pending_policy_snapshot')
            AND ($5::text IS NULL OR EXISTS(SELECT 1 FROM current_manifest cm
                WHERE cm.policy_snapshot IS NOT NULL
                  AND cm.policy_snapshot=aa.details->'pending_policy_snapshot'))),
        'policy_checkpoint_recorded', (aa.pending_checkpoint_rev IS NOT NULL
            AND aa.revision > aa.pending_checkpoint_rev
            AND aa.details->'last_checkpoint' IS NOT NULL
            AND aa.details->'last_checkpoint'<>'null'::jsonb
            AND aa.details->'last_checkpoint' IS DISTINCT FROM aa.details->'pending_policy_checkpoint'
            AND EXISTS(SELECT 1 FROM (
                SELECT w.id FROM checklist.workflow_records w
                WHERE w.project_id=$1 AND w.task_id=$2 AND w.parent_id=aa.id
                  AND w.family='checkpoint' AND w.actor=c.principal
                ORDER BY w.created_at DESC, w.id DESC LIMIT 1
            ) latest_cp
            WHERE NOT COALESCE(jsonb_typeof(aa.details->'pending_policy_checkpoint_id')='string'
                AND aa.details->>'pending_policy_checkpoint_id'=latest_cp.id, false))),
        'has_writable_children', EXISTS(SELECT 1 FROM descendants d
            JOIN checklist.reservations r ON r.project_id=$1 AND r.attempt_id=d.id
            WHERE r.released_at IS NULL AND r.permission='write'),
        'has_active_source_execution', EXISTS(SELECT 1 FROM checklist.workflow_records w
            WHERE w.project_id=$1 AND w.family='source_execution'
              AND (w.parent_id=aa.id OR w.parent_id IN (SELECT id FROM descendants))
              AND (w.state IN ('queued','running','interrupted') OR w.details->'process_stop_unverified'='true'::jsonb)),
        'has_active_file_scopes', EXISTS(SELECT 1 FROM checklist.reservations r
            WHERE r.project_id=$1 AND r.attempt_id=aa.id AND r.released_at IS NULL AND r.storage_id IS NOT NULL),
        'review_request_id', aa.review_request_id, 'manifest_id', aa.manifest_id, 'gate', aa.gate,
        'active_review_request_valid', (aa.phase='review' AND aa.manifest_id=$5
            AND aa.review_request_id IS NOT NULL AND aa.gate IS NOT NULL AND aa.gate<>'human_approval'
            AND EXISTS(SELECT 1 FROM checklist.review_requests q JOIN current_manifest m ON m.id=q.manifest_id
                WHERE q.project_id=$1 AND q.task_id=$2 AND q.id=aa.review_request_id
                  AND q.gate=aa.gate AND q.state='active' AND m.acceptance_revision=$6)),
        'draft_binding_valid', (aa.phase='review' AND aa.same_store
            AND NOT COALESCE(aa.details->'policy_authority_revoked'='true'::jsonb, false)
            AND aa.details->'review_draft'->'params' IS NOT NULL
            AND aa.details->'review_draft'->>'author'=aa.principal
            AND aa.details->'review_draft'->>'session_id'=aa.session_id
            AND aa.details->'review_draft'->>'generation'=aa.authorization_generation::text
            AND aa.details->'review_draft'->>'token_epoch'=aa.token_epoch::text
            AND dr.session_id IS NOT NULL AND aa.principal=dr.principal
            AND aa.authorization_generation=dr.session_generation
            AND aa.details->>'installation'=dr.installation AND aa.details->>'execution_domain'=dr.domain
            AND aa.details->>'workspace_id'=dr.workspace_id
            AND aa.details->>'workspace_revision'=dr.workspace_revision::text),
        'draft_author_is_caller', (c.principal IS NOT NULL AND aa.principal=c.principal),
        'draft_reviewer_provider', dr.provider,
        'draft_reviewer_roles', dr.roles,
        'draft_reviewer_is_contributor', EXISTS(
            SELECT 1 FROM recorded_contributors r
            LEFT JOIN checklist.sessions rs ON rs.id=r.session
            WHERE dr.session_id IS NOT NULL AND (r.principal=dr.principal OR r.session=dr.session_id
              OR (dr.conversation IS NOT NULL AND (
                  (rs.native_conversation_id=dr.conversation
                   AND (rs.native_subagent_id IS NULL OR dr.subagent IS NULL OR rs.native_subagent_id=dr.subagent))
                  OR right(r.label, length(dr.conversation)+1)='/'||dr.conversation))))
    ) FROM active_attempt aa LEFT JOIN caller c ON true LEFT JOIN draft_reviewer dr ON true LEFT JOIN ticket t ON true)
)
