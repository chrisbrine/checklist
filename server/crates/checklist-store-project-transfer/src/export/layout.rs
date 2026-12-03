pub(super) const MEDIA: &[&str] = &[
    "media_review_type",
    "media_review_type_revision",
    "media_round",
    "media_round_manifest",
    "media_review_context",
    "media_context_attention",
    "media_context_reconciliation",
    "media_item",
    "media_item_target",
    "media_candidate",
    "media_owner_decision",
    "media_suggestion",
    "media_rework_link",
    "media_intake",
    "media_intake_plan",
    "media_intake_row",
    "media_intake_chunk",
    "media_bulk_operation",
    "media_bulk_chunk",
];
pub(super) const IMMUTABLE_MEDIA: &[&str] = &[
    "media_review_type_revision",
    "media_round_manifest",
    "media_review_context",
    "media_context_reconciliation",
    "media_item_target",
    "media_candidate",
    "media_owner_decision",
    "media_suggestion",
    "media_intake_plan",
    "media_intake_chunk",
    "media_bulk_operation",
    "media_bulk_chunk",
];
pub(super) const RELATED: &[&str] = &[
    "import_record",
    "import_receipt",
    "policy_revision",
    "task_alias",
    "finding_resolution",
    "manifest",
    "session",
    "profiles",
    "task_session",
    "source_capture",
    "source_execution",
    "batch_claim",
    "batch_disposition",
    "triage_membership_interval",
    "triage_membership_exit",
    "project_context_revision",
    "checkpoint",
    "policy_proposal",
    "taxonomy_revision",
    "storage_job",
    "storage_hold",
    "events",
];

// Canonical record properties stored as ordinary columns. The remaining
// properties come from the family's retained record body, never SQL internals.
pub(super) const STANDARD: &[(&str, &str, &[&str])] = &[
    (
        "status",
        "statuses",
        &[
            "name",
            "category",
            "color",
            "sort_order",
            "retired",
            "updated_at",
        ],
    ),
    ("tag", "tags", &["name", "color", "sort_order", "retired"]),
    (
        "relation",
        "relations",
        &[
            "source_task_id",
            "target_task_id",
            "relation",
            "required",
            "state",
            "created_at",
        ],
    ),
    (
        "attachment",
        "attachments",
        &[
            "task_id",
            "artifact_id",
            "name",
            "mode",
            "availability",
            "sha256",
            "size",
            "keep_original",
            "unlinked",
            "created_at",
        ],
    ),
    (
        "attempt",
        "attempts",
        &[
            "task_id",
            "session_id",
            "principal",
            "phase",
            "state",
            "parent_attempt_id",
            "review_request_id",
            "manifest_id",
            "gate",
            "return_triage_id",
            "policy_revision",
            "started_at",
            "ended_at",
        ],
    ),
    (
        "review_request",
        "review_requests",
        &[
            "task_id",
            "manifest_id",
            "gate",
            "state",
            "prior_request_id",
            "created_at",
            "closed_at",
        ],
    ),
    (
        "review",
        "reviews",
        &[
            "task_id",
            "review_request_id",
            "manifest_id",
            "actor",
            "gate",
            "verdict",
            "created_at",
            "supersedes_verdict_id",
        ],
    ),
    (
        "finding",
        "findings",
        &[
            "task_id",
            "gate",
            "severity",
            "state",
            "first_review_id",
            "latest_resolution_id",
            "created_at",
        ],
    ),
    (
        "direction_disposition",
        "direction_dispositions",
        &[
            "task_id",
            "direction_id",
            "attempt_id",
            "disposition",
            "actor",
            "created_at",
        ],
    ),
    (
        "message",
        "messages",
        &[
            "task_id",
            "triage_id",
            "epic_id",
            "reply_to",
            "conversation_id",
            "author",
            "author_session_id",
            "origin",
            "kind",
            "audience",
            "body",
            "requires_action",
            "pickup_pending",
            "created_at",
        ],
    ),
    (
        "delivery",
        "deliveries",
        &[
            "message_id",
            "recipient_session_id",
            "recipient_attempt_id",
            "recipient_role",
            "state",
            "push_state",
            "hook_state",
            "created_at",
            "acknowledged_at",
            "updated_at",
            "external_outcome",
            "deduplication_ref",
        ],
    ),
];

// Join typed associations before shaping and redacting the canonical rows.
pub(super) const JOINS: &[(&str, &str, &[&str])] = &[
    ("session",
        "SELECT to_jsonb(s)||jsonb_build_object('project_ids',jsonb_build_array($1::text),'details',
            s.details-ARRAY['workspace','host_identity_ref','adapter_registry_id','machine_id'])
         FROM checklist.session_projects p JOIN checklist.sessions s ON s.id=p.session_id
         WHERE p.project_id=$1 ORDER BY s.id LIMIT 30001",
        &["principal", "provider", "parent_session_id", "state", "last_seen", "ended_at", "project_ids"]),
    ("triage_membership_interval",
        "SELECT to_jsonb(m)||jsonb_build_object(
             'revision',GREATEST(m.revision - (m.exit_id IS NOT NULL)::int,1),
             'details',jsonb_build_object('membership_snapshot',
               jsonb_build_object('membership_id',m.id,'task_id',m.task_id,'joined_at',m.joined_at))
               || (m.details-'exit'))
         FROM checklist.triage_memberships m WHERE m.project_id=$1 ORDER BY m.id LIMIT 30001",
        &["triage_id", "task_id", "joined_at", "actor"]),
    ("triage_membership_exit",
        "SELECT jsonb_build_object('details',COALESCE(m.details->'exit','{}') ||
            jsonb_strip_nulls(jsonb_build_object(
              'triage_key',COALESCE(m.details->'exit'->'triage_key',m.details->'triage_key',to_jsonb(t.key)),
              'triage_name',COALESCE(m.details->'exit'->'triage_name',m.details->'triage_name',to_jsonb(t.name)),
              'previous_membership',COALESCE(m.details->'exit'->'previous_membership',m.details->'membership_snapshot',
                jsonb_build_object('membership_id',m.id,'task_id',m.task_id,'joined_at',m.joined_at)))),
            'id',m.exit_id,'project_id',m.project_id,'revision',1,'membership_id',m.id,
            'task_id',m.task_id,'triage_id',m.triage_id,'exited_at',m.exited_at,'reason',m.exit_reason,
            'actor',COALESCE(m.details->'exit'->>'actor',m.actor))
         FROM checklist.triage_memberships m JOIN checklist.triages t
           ON (t.project_id,t.id)=(m.project_id,m.triage_id)
         WHERE m.project_id=$1 AND m.exit_id IS NOT NULL ORDER BY m.exit_id LIMIT 30001",
        &["membership_id", "task_id", "triage_id", "exited_at", "reason", "actor"]),
    ("conversation",
        "SELECT to_jsonb(c)||jsonb_build_object('participants',COALESCE((
            SELECT jsonb_agg(p.session_id ORDER BY p.session_id)
            FROM checklist.conversation_participants p
            WHERE (p.project_id,p.conversation_id)=(c.project_id,c.id)),'[]'::jsonb))
         FROM checklist.conversations c WHERE c.project_id=$1 ORDER BY c.id LIMIT 30001",
        &["participants", "owner_participant", "created_at"]),
    ("request",
        "SELECT to_jsonb(r)||jsonb_build_object('details',r.details||r.form,
            'requester',r.requester_label,'responses',COALESCE((
            SELECT jsonb_agg(s.payload||jsonb_build_object('id',s.id,'revision',s.revision,
                'form_revision',s.form_revision,'origin',s.origin,'created_at',s.created_at)
                ORDER BY s.created_at,s.id) FROM checklist.request_responses s
            WHERE (s.project_id,s.request_id)=(r.project_id,r.id)),'[]'::jsonb))
         FROM checklist.human_requests r WHERE r.project_id=$1 ORDER BY r.id LIMIT 30001",
        &["task_id", "requester_session_id", "requester", "form_revision", "target_attachment_id",
          "target_manifest_id", "target_digest", "blocking", "state", "owner_snoozed", "created_at",
          "updated_at", "responses"]),
    ("batch",
        "SELECT to_jsonb(b)||jsonb_build_object('members',COALESCE((
            SELECT jsonb_agg(s.snapshot ORDER BY s.ordinal) FROM checklist.batch_members s
            WHERE (s.project_id,s.batch_id)=(b.project_id,b.id)),'[]'::jsonb))
         FROM checklist.batches b WHERE b.project_id=$1 ORDER BY b.id LIMIT 30001",
        &["triage_id", "phase", "policy_revision", "triage_revision", "digest", "created_at", "members"]),
    ("storage_job",
        "SELECT to_jsonb(j) FROM checklist.storage_jobs j WHERE project_id=$1
         AND (kind='media_attachment_owner' OR kind='attachment_import'
             AND jsonb_typeof(details->'attachment_owner_id')='string') ORDER BY id LIMIT 30001",
        &["task_id", "kind", "state", "created_at", "updated_at", "completed_at"]),
    ("storage_hold",
        "SELECT to_jsonb(h)||jsonb_build_object(
             'owner_id',COALESCE(h.details->>'owner_id',h.owner_reference_id))
         FROM checklist.storage_holds h
         WHERE h.project_id=$1 AND h.kind='media_reference' ORDER BY h.id LIMIT 30001",
        &["attachment_id", "owner_id", "kind", "state", "expires_at"]),
];
