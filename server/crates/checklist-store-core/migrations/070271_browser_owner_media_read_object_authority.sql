-- CL-1042: Media Review originals use reader holds without an attachment.
-- Restore the media_read parent from 070263 under the unified 070268 owner scope.

CREATE OR REPLACE FUNCTION checklist.object_authority(
    issuer text, project text, owner boolean, required_role text, action text,
    needs_write boolean, grant_id uuid
) RETURNS TABLE(principal text, issuer_generation bigint, grant_generation bigint,
                epoch bigint, incarnation uuid)
LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog AS $$
DECLARE
    v_family uuid;
    v_hold text;
    v_object uuid;
    v_parent text;
    v_archived boolean;
BEGIN
    IF owner IS DISTINCT FROM false OR needs_write IS DISTINCT FROM false
        OR required_role IS DISTINCT FROM 'browser_reader'
        OR action IS DISTINCT FROM 'media_read'
    THEN
        RETURN;
    END IF;

    IF NOT pg_catalog.pg_try_advisory_xact_lock_shared(4849322660381414401) THEN
        RETURN;
    END IF;

    SELECT inst.authority_epoch, inst.incarnation
    INTO epoch, incarnation
    FROM checklist.installation inst
    WHERE inst.singleton AND inst.admission_mode = 'writable'
      AND NOT pg_catalog.pg_is_in_recovery()
      AND NOT EXISTS (
          SELECT 1 FROM checklist.promotion_boundary pb WHERE pb.promoted_at IS NULL
      );
    IF NOT FOUND THEN RETURN; END IF;

    SELECT ib.principal, ib.generation INTO principal, issuer_generation
    FROM checklist.issuer_bindings ib
    JOIN checklist.identity_browser_readers br ON br.issuer_id = ib.id
    WHERE ib.id = issuer AND ib.kind = 'browser_reader' AND ib.revoked_at IS NULL
    FOR SHARE OF ib, br;
    IF NOT FOUND THEN RETURN; END IF;

    SELECT rh.family_id, rh.hold_id, rh.object_id, rh.parent_capability
    INTO v_family, v_hold, v_object, v_parent
    FROM checklist.identity_browser_read_holds rh
    JOIN checklist.transfer_grants tg ON tg.hold_id = rh.hold_id
    WHERE tg.id = grant_id AND rh.issuer_id = issuer AND rh.project_id = project;
    IF NOT FOUND THEN RETURN; END IF;

    PERFORM 1 FROM checklist.identity_token_families tf
    WHERE tf.id = v_family AND tf.issuer_id = issuer
      AND tf.authority_epoch = epoch
      AND tf.incarnation = object_authority.incarnation
      AND tf.revoked_at IS NULL
    FOR SHARE OF tf;
    IF NOT FOUND THEN RETURN; END IF;

    SELECT pr.archived INTO v_archived
    FROM checklist.projects pr WHERE pr.id = project
    FOR SHARE OF pr;
    IF NOT FOUND OR v_archived THEN RETURN; END IF;

    grant_generation := 1;

    PERFORM 1 FROM checklist.objects obj
    WHERE obj.id = v_object AND obj.project_id = project
      AND obj.state = 'available' AND obj.bucket_role = 'managed'
      AND obj.provider_version IS NULL
      AND NOT EXISTS (
          SELECT 1 FROM checklist.object_removal_intents ri
          WHERE ri.object_id = obj.id AND ri.state = 'admitted'
      )
    FOR SHARE OF obj;
    IF NOT FOUND THEN RETURN; END IF;

    PERFORM 1 FROM checklist.storage_holds sh
    WHERE sh.id = v_hold AND sh.project_id = project AND sh.object_id = v_object
      AND sh.state = 'active'
      AND sh.owner_reference_id = principal
      AND sh.details->>'closed' IS DISTINCT FROM 'true'
      AND (
          (v_parent = 'projects_read' AND sh.kind = 'project_icon_reader' AND sh.attachment_id IS NULL)
          OR (v_parent = 'ticket_detail_read' AND sh.kind = 'reader' AND sh.attachment_id IS NOT NULL)
          OR (v_parent = 'needs_you_read' AND sh.kind = 'reader' AND sh.attachment_id IS NULL)
          OR (v_parent = 'media_read' AND sh.kind = 'reader' AND sh.attachment_id IS NULL)
      )
    FOR SHARE OF sh;
    IF NOT FOUND THEN RETURN; END IF;

    PERFORM 1 FROM checklist.identity_browser_read_holds rh
    JOIN checklist.transfer_grants tg ON tg.hold_id = rh.hold_id AND tg.id = grant_id
    JOIN checklist.storage_holds sh ON sh.id = rh.hold_id
    JOIN checklist.objects obj ON obj.id = rh.object_id
    WHERE rh.hold_id = v_hold AND rh.issuer_id = issuer AND rh.project_id = project
      AND rh.family_id = v_family
      AND rh.parent_capability = v_parent
      AND rh.grant_generation = object_authority.grant_generation
      AND rh.object_id = v_object AND rh.object_version = obj.object_version
      AND rh.object_sha256 = obj.sha256
      AND rh.admissions_closed_at IS NULL
      AND rh.delivery_deadline > pg_catalog.clock_timestamp()
      AND sh.expires_at >= rh.delivery_deadline
      AND tg.issuer_id = issuer
      AND tg.issuer_generation = object_authority.issuer_generation
      AND tg.generation = object_authority.grant_generation
      AND tg.object_id = v_object
      AND tg.method = 'GET' AND tg.object_role = 'managed' AND tg.upload_id IS NULL
      AND rh.delivery_deadline >= tg.expires_at + interval '901 seconds'
      AND (
          (tg.range_to IS NULL AND tg.expected_bytes = obj.size)
          OR (tg.range_to IS NOT NULL AND tg.range_to < obj.size)
      )
      AND tg.locator->'authority_epoch' = pg_catalog.to_jsonb(epoch)
      AND NOT (tg.locator ? 'agent_scope')
      AND tg.locator->'browser_scope' = pg_catalog.jsonb_build_object(
          'hold_id', v_hold, 'issuer_id', issuer, 'family_id', v_family,
          'project_id', project,
          'grant_generation', rh.grant_generation,
          'object_id', v_object, 'object_version', rh.object_version,
          'object_sha256', pg_catalog.encode(rh.object_sha256, 'hex'),
          'parent_capability', v_parent
      )
    FOR SHARE OF rh, tg;
    IF FOUND THEN RETURN NEXT; END IF;
END
$$;
