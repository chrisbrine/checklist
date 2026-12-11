CREATE TABLE checklist.identity_browser_read_holds (
    hold_id checklist.entity_id PRIMARY KEY
        REFERENCES checklist.storage_holds(id) ON DELETE CASCADE,
    issuer_id checklist.entity_id NOT NULL REFERENCES checklist.identity_browser_readers(issuer_id),
    family_id uuid NOT NULL REFERENCES checklist.identity_token_families(id),
    project_id checklist.entity_id NOT NULL,
    grant_generation checklist.revision_number NOT NULL,
    object_id uuid NOT NULL REFERENCES checklist.objects(id),
    object_version checklist.revision_number NOT NULL,
    object_sha256 checklist.sha256_digest NOT NULL,
    parent_capability text NOT NULL CHECK (parent_capability IN
        ('projects_read','ticket_detail_read','needs_you_read')),
    delivery_deadline timestamptz NOT NULL CHECK (pg_catalog.isfinite(delivery_deadline)),
    admissions_closed_at timestamptz,
    delivery_ended_at timestamptz,
    release_verifier checklist.sha256_digest NOT NULL,
    FOREIGN KEY (project_id, issuer_id) REFERENCES checklist.project_grants(project_id, issuer_id),
    CHECK (delivery_ended_at IS NULL OR
        (admissions_closed_at IS NOT NULL AND delivery_ended_at >= admissions_closed_at))
);

REVOKE ALL ON TABLE checklist.identity_browser_read_holds FROM PUBLIC;

CREATE UNIQUE INDEX browser_transfer_hold_once ON checklist.transfer_grants(hold_id)
    WHERE locator ? 'browser_scope';

CREATE TRIGGER browser_hold_authority AFTER UPDATE OF admissions_closed_at, delivery_ended_at
    ON checklist.identity_browser_read_holds FOR EACH ROW
    WHEN (OLD.admissions_closed_at IS DISTINCT FROM NEW.admissions_closed_at
       OR OLD.delivery_ended_at IS DISTINCT FROM NEW.delivery_ended_at)
    EXECUTE FUNCTION checklist.notify_browser_authority();

CREATE FUNCTION checklist.object_authority(
    issuer text, project text, owner boolean, required_role text, action text,
    needs_write boolean, grant_id uuid
) RETURNS TABLE(principal text, issuer_generation bigint, grant_generation bigint,
                epoch bigint, incarnation uuid)
LANGUAGE plpgsql SECURITY INVOKER SET search_path = pg_catalog AS $$
DECLARE
    family uuid;
    held text;
    object uuid;
    parent text;
    archived boolean;
BEGIN
    IF owner IS DISTINCT FROM false OR needs_write IS DISTINCT FROM false
        OR required_role IS DISTINCT FROM 'browser_reader' OR action IS DISTINCT FROM 'media_read'
        OR NOT pg_catalog.pg_try_advisory_xact_lock_shared(4849322660381414401)
    THEN RETURN; END IF;

    SELECT i.authority_epoch, i.incarnation INTO epoch, incarnation
    FROM checklist.installation i
    WHERE i.singleton AND i.admission_mode = 'writable'
      AND NOT pg_catalog.pg_is_in_recovery()
      AND NOT EXISTS (SELECT FROM checklist.promotion_boundary p WHERE p.promoted_at IS NULL);
    IF NOT FOUND THEN RETURN; END IF;

    SELECT i.principal, i.generation INTO principal, issuer_generation
    FROM checklist.issuer_bindings i
    WHERE i.id = issuer AND i.kind = 'browser_reader' AND i.revoked_at IS NULL
    FOR SHARE OF i;
    IF NOT FOUND THEN RETURN; END IF;

    PERFORM FROM checklist.identity_browser_readers r WHERE r.issuer_id = issuer FOR SHARE OF r;
    IF NOT FOUND THEN RETURN; END IF;

    -- Discover the identifiers, then pin authority before locking the object and hold.
    SELECT b.family_id, b.hold_id, b.object_id, b.parent_capability INTO family, held, object, parent
    FROM checklist.transfer_grants g JOIN checklist.identity_browser_read_holds b ON b.hold_id = g.hold_id
    WHERE g.id = grant_id AND b.issuer_id = issuer AND b.project_id = project;
    IF NOT FOUND THEN RETURN; END IF;

    PERFORM FROM checklist.identity_token_families f
    WHERE f.id = family AND f.issuer_id = issuer AND f.incarnation = object_authority.incarnation
      AND f.authority_epoch = epoch AND f.revoked_at IS NULL FOR SHARE OF f;
    IF NOT FOUND THEN RETURN; END IF;

    SELECT p.archived INTO archived FROM checklist.projects p
    WHERE p.id = project FOR SHARE OF p;
    IF NOT FOUND OR archived THEN RETURN; END IF;

    SELECT s.generation INTO grant_generation FROM checklist.project_grants s
    WHERE s.project_id = project AND s.issuer_id = issuer AND s.revoked_at IS NULL
      AND s.workspace_id IS NULL AND s.capabilities ?& ARRAY['projects_read','media_read',parent]
    FOR SHARE OF s;
    IF NOT FOUND THEN RETURN; END IF;

    PERFORM FROM checklist.objects o WHERE o.id = object AND o.project_id = project
      AND o.bucket_role = 'managed' AND o.state = 'available' AND o.provider_version IS NULL
      AND NOT EXISTS (SELECT FROM checklist.object_removal_intents d
                      WHERE d.object_id = o.id AND d.state = 'admitted')
    FOR SHARE OF o;
    IF NOT FOUND THEN RETURN; END IF;

    PERFORM FROM checklist.storage_holds h
    WHERE h.id = held AND h.project_id = project AND h.object_id = object AND h.state = 'active'
      AND h.kind = CASE WHEN parent = 'projects_read' THEN 'project_icon_reader' ELSE 'reader' END
      AND (h.attachment_id IS NOT NULL) = (parent = 'ticket_detail_read')
      AND h.owner_reference_id = principal AND h.details->>'closed' IS DISTINCT FROM 'true'
    FOR SHARE OF h;
    IF NOT FOUND THEN RETURN; END IF;

    PERFORM FROM checklist.identity_browser_read_holds b
    JOIN checklist.storage_holds h ON h.id = b.hold_id
    JOIN checklist.transfer_grants g ON g.id = grant_id AND g.hold_id = b.hold_id
    JOIN checklist.objects o ON o.id = b.object_id
    WHERE b.hold_id = held AND b.issuer_id = issuer AND b.project_id = project
      AND b.family_id = family AND b.parent_capability = parent
      AND b.grant_generation = object_authority.grant_generation AND b.object_id = object
      AND b.object_version = o.object_version AND b.object_sha256 = o.sha256
      AND b.admissions_closed_at IS NULL AND b.delivery_deadline > pg_catalog.clock_timestamp()
      AND h.expires_at >= b.delivery_deadline
      AND g.issuer_id = issuer AND g.issuer_generation = object_authority.issuer_generation
      AND g.generation = object_authority.grant_generation AND g.object_id = object
      AND g.method = 'GET' AND g.object_role = 'managed' AND g.upload_id IS NULL
      AND b.delivery_deadline >= g.expires_at + interval '901 seconds'
      AND CASE WHEN g.range_to IS NULL THEN g.expected_bytes = o.size ELSE g.range_to < o.size END
      AND g.locator->'authority_epoch' = pg_catalog.to_jsonb(epoch)
      AND NOT (g.locator ? 'agent_scope')
      AND g.locator->'browser_scope' = pg_catalog.jsonb_build_object(
          'issuer_id', issuer, 'family_id', family, 'project_id', project,
          'grant_generation', b.grant_generation, 'object_id', object,
          'object_version', b.object_version, 'object_sha256', pg_catalog.encode(b.object_sha256,'hex'),
          'hold_id', held, 'parent_capability', parent)
    FOR SHARE OF b,g;
    IF FOUND THEN RETURN NEXT; END IF;
END
$$;

REVOKE ALL ON FUNCTION checklist.object_authority(text,text,boolean,text,text,boolean,uuid) FROM PUBLIC;
