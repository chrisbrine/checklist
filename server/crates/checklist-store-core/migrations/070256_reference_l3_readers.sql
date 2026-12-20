-- CL-782 phase B: clear_object_reason (040200, wrapped by clear_object_reason_v2 in 070232)
-- reads Epic references through the 070255 gate. Its branches keep their order and meaning;
-- each multi-table branch is now a named predicate, and the retained-reference branch probes
-- each of the object's two names (ID and key) through epic_refs_to.
SET LOCAL search_path TO checklist, pg_catalog;

-- ticket_work_pending: the object's ticket has an active attempt, verification, review,
-- source execution or open owner request.
CREATE FUNCTION clear_object_work_pending(target objects) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
    SELECT EXISTS (
          SELECT FROM tickets t
          WHERE (t.project_id,t.id)=(target.project_id,target.ticket_id)
            AND (t.active_attempt_id IS NOT NULL OR t.details->>'active_verification_request_id' IS NOT NULL)
      ) OR EXISTS (
          SELECT FROM attempts a WHERE (a.project_id,a.task_id)=(target.project_id,target.ticket_id)
            AND a.state='active'
      ) OR EXISTS (
          SELECT FROM review_requests r WHERE (r.project_id,r.task_id)=(target.project_id,target.ticket_id)
            AND r.state NOT IN ('pass','reject','passed','rejected','closed','canceled','cancelled',
                'superseded','resolved','waived','returned','evidence_missing','not_run','blocked')
      ) OR EXISTS (
          SELECT FROM workflow_records w WHERE (w.project_id=target.project_id OR w.project_id IS NULL)
            AND w.family='source_execution' AND COALESCE(w.task_id,w.details->>'task_id')=target.ticket_id
            AND (COALESCE(w.state,w.details->>'state') IN ('queued','running','interrupted','unknown')
                 OR w.details->'process_stop_unverified'='true'::jsonb)
      ) OR EXISTS (
          SELECT FROM human_requests h WHERE (h.project_id,h.task_id)=(target.project_id,target.ticket_id)
            AND h.state NOT IN ('answered','canceled','cancelled','superseded','resolved')
      )
$$;

-- active_hold (with objects.hold): an unexpired active hold on the object or on an
-- attachment that actively references it.
CREATE FUNCTION clear_object_hold_active(target objects, at_time timestamptz) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
    SELECT EXISTS (
          SELECT FROM storage_holds h
          WHERE h.state='active' AND (h.expires_at IS NULL OR h.expires_at>at_time)
            AND (h.object_id=target.id OR EXISTS (
                SELECT FROM object_references r WHERE r.object_id=target.id AND r.active
                  AND r.ref_kind='attachment' AND (r.project_id,r.ref_id)=(h.project_id,h.attachment_id)
            ))
    )
$$;

-- active_reader: an unexpired GET grant or an unfinished admission of one.
CREATE FUNCTION clear_object_reader_active(target objects, at_time timestamptz) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
    SELECT EXISTS (
          SELECT FROM transfer_grants g WHERE g.object_id=target.id AND g.method='GET'
            AND (g.expires_at>at_time OR EXISTS (SELECT FROM transfer_admissions a WHERE a.grant_id=g.id
                                            AND a.finished_at IS NULL AND a.deadline>at_time))
    )
$$;

-- active_reference: an active reference other than the object's own series head.
CREATE FUNCTION clear_object_reference_active(target objects) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
    SELECT EXISTS (
          SELECT FROM object_references r WHERE r.object_id=target.id AND r.active
            AND NOT (r.ref_kind='object_series' AND r.representation='current'
                     AND r.ref_id=target.object_series_id::text
                     AND r.project_id IS NOT DISTINCT FROM target.project_id
                     AND r.ticket_id IS NOT DISTINCT FROM target.ticket_id)
    )
$$;

-- retained_reference: a record source names the object's ID or key, other than the object
-- itself, one of its storage holds, its own series head or an inactive reference to it.
CREATE FUNCTION clear_object_reference_retained(target objects) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
    SELECT EXISTS (
        SELECT FROM (VALUES (target.id::text), (target.object_key::text)) named(name)
        CROSS JOIN LATERAL epic_refs_to(named.name) e
        WHERE e.source_kind='record'
          AND e.source_id<>epic_reference_source_id('objects','record',jsonb_build_object('id',target.id))
          AND NOT EXISTS (
              SELECT FROM storage_holds h WHERE h.object_id=target.id
                AND e.source_id=epic_reference_source_id('storage_holds','record',to_jsonb(h))
          )
          AND NOT EXISTS (
              SELECT FROM object_references r WHERE r.object_id=target.id
                AND ((r.ref_kind='object_series' AND r.representation='current'
                      AND r.ref_id=target.object_series_id::text
                      AND r.project_id IS NOT DISTINCT FROM target.project_id
                      AND r.ticket_id IS NOT DISTINCT FROM target.ticket_id) OR NOT r.active)
                AND e.source_id=epic_reference_source_id('object_references','record',to_jsonb(r))
          )
    )
$$;

-- backup_required unless a cleanup backup generation holds these exact bytes.
CREATE FUNCTION clear_object_backup_present(target objects) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
    SELECT EXISTS (
          SELECT FROM backup_objects b JOIN cleanup_backup_generations g ON g.id=b.backup_id
          JOIN backup_generations generation ON generation.id=g.id
          JOIN objects m ON m.id=generation.manifest_object
          WHERE b.object_id=target.id AND (b.size,b.sha256)=(target.size,target.sha256)
            AND b.provider_version IS NULL AND m.bucket_role='operator_recovery'
            AND m.state='available' AND m.sha256=generation.manifest_sha256
    )
$$;

-- The first reason the object cannot be cleared now, or NULL; same branches and order as 040200.
CREATE OR REPLACE FUNCTION clear_object_reason(target objects, at_time timestamptz) RETURNS text
LANGUAGE sql STABLE SET search_path = pg_catalog, checklist AS $$
    SELECT CASE
      WHEN target.state='trash_pending' THEN 'removal_in_flight'
      WHEN target.state='trashed' THEN 'protected_trash'
      WHEN target.state<>'available' THEN 'unavailable'
      WHEN clear_object_work_pending(target) THEN 'ticket_work_pending'
      WHEN target.hold OR clear_object_hold_active(target, at_time) THEN 'active_hold'
      WHEN clear_object_reader_active(target, at_time) THEN 'active_reader'
      WHEN clear_object_reference_active(target) THEN 'active_reference'
      WHEN NOT EXISTS (SELECT FROM epic_reference_fence WHERE singleton AND index_ready)
           OR EXISTS (SELECT FROM epic_unproven_sources) THEN 'reference_unproved'
      WHEN clear_object_reference_retained(target) THEN 'retained_reference'
      WHEN target.retain_until>at_time THEN 'not_due'
      WHEN NOT clear_object_backup_present(target) THEN 'backup_required'
      ELSE NULL
    END
$$;
