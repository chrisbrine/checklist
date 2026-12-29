-- CL-1034: Authorize live browser_reader issuers on owner object operations
-- (staged file/icon uploads, attachment mutations, and transfer-edge PUTs)
-- identically to owner_device issuers, checking live non-archived projects
-- directly with grant_generation = 1 and zero separate project_grants rows.

CREATE OR REPLACE FUNCTION checklist.object_authority(
    issuer text, project text, owner boolean, required_role text, action text, needs_write boolean
) RETURNS TABLE(principal text, issuer_generation bigint, grant_generation bigint, epoch bigint, incarnation uuid)
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
DECLARE
    v_kind text;
    v_workspace text;
    v_worker boolean := (required_role = 'worker');
    v_archived boolean;
BEGIN
    IF NOT pg_catalog.pg_try_advisory_xact_lock_shared(4849322660381414401) THEN
        RETURN;
    END IF;

    SELECT inst.authority_epoch, inst.incarnation
    INTO epoch, incarnation
    FROM checklist.installation inst
    WHERE inst.singleton
      AND inst.admission_mode = 'writable'
      AND NOT pg_catalog.pg_is_in_recovery()
      AND NOT EXISTS (SELECT 1 FROM checklist.promotion_boundary pb WHERE pb.promoted_at IS NULL);
    IF NOT FOUND THEN RETURN; END IF;

    SELECT ib.principal, ib.generation, ib.kind
    INTO principal, issuer_generation, v_kind
    FROM checklist.issuer_bindings ib
    WHERE ib.id = issuer
      AND ib.revoked_at IS NULL
      AND (
          (owner AND ib.kind IN ('owner_device', 'browser_reader'))
          OR (NOT owner AND ib.kind = 'agent_session')
      )
    FOR SHARE OF ib;
    IF NOT FOUND THEN RETURN; END IF;

    IF owner AND v_kind = 'browser_reader' THEN
        PERFORM 1 FROM checklist.identity_browser_readers br WHERE br.issuer_id = issuer FOR SHARE OF br;
        IF NOT FOUND THEN RETURN; END IF;
        SELECT pr.archived INTO v_archived FROM checklist.projects pr WHERE pr.id = project FOR SHARE OF pr;
        IF NOT FOUND OR v_archived THEN RETURN; END IF;
        SELECT ob.principal::text INTO principal FROM checklist.issuer_bindings ob WHERE ob.kind = 'owner_device' ORDER BY ob.id LIMIT 1;
        IF NOT FOUND OR principal IS NULL THEN RETURN; END IF;
        grant_generation := 1;
        RETURN NEXT;
        RETURN;
    END IF;

    IF NOT owner THEN
        PERFORM 1 FROM checklist.identity_broker_sessions bs WHERE bs.session_id = issuer FOR SHARE OF bs;
        IF NOT FOUND THEN RETURN; END IF;
    END IF;

    SELECT pg.generation, pg.workspace_id
    INTO grant_generation, v_workspace
    FROM checklist.project_grants pg
    WHERE pg.project_id = project AND pg.issuer_id = issuer AND pg.revoked_at IS NULL
    FOR SHARE OF pg;
    IF NOT FOUND THEN RETURN; END IF;

    IF owner THEN
        IF v_workspace IS NULL THEN RETURN NEXT; END IF;
        RETURN;
    END IF;

    PERFORM 1
    FROM checklist.identity_broker_sessions bs
    JOIN checklist.sessions sess ON sess.id = bs.session_id
    JOIN checklist.workspace_grants home_wg ON home_wg.id = bs.workspace_id AND home_wg.machine_id = sess.machine_id
    JOIN checklist.issuer_bindings mach ON mach.id = sess.machine_id
    JOIN checklist.identity_machines imach ON imach.issuer_id = mach.id
    JOIN checklist.project_grants mach_home ON mach_home.project_id = home_wg.project_id
        AND mach_home.issuer_id = mach.id AND mach_home.generation = bs.machine_grant_generation
        AND mach_home.revoked_at IS NULL AND (mach_home.workspace_id IS NULL OR mach_home.workspace_id = home_wg.id)
    JOIN checklist.project_grants sess_home ON sess_home.project_id = home_wg.project_id
        AND sess_home.issuer_id = sess.id AND sess_home.workspace_id = home_wg.id AND sess_home.revoked_at IS NULL
    JOIN checklist.project_grants sess_proj ON sess_proj.project_id = project AND sess_proj.issuer_id = sess.id
    JOIN checklist.workspace_grants eff_wg ON eff_wg.id = COALESCE(v_workspace, home_wg.id)
        AND eff_wg.machine_id = sess.machine_id AND eff_wg.binding_scope = home_wg.binding_scope AND eff_wg.revoked_at IS NULL
    JOIN checklist.identity_workspace_capabilities wg_cap ON wg_cap.workspace_id = eff_wg.id
    JOIN checklist.project_grants mach_proj ON mach_proj.project_id = project AND mach_proj.issuer_id = mach.id
        AND mach_proj.revoked_at IS NULL AND (mach_proj.workspace_id IS NULL OR mach_proj.workspace_id = eff_wg.id)
    WHERE sess.id = issuer
      AND sess.authorization_generation = issuer_generation
      AND sess.principal = object_authority.principal
      AND sess.state = 'active'
      AND sess.ended_at IS NULL
      AND home_wg.revision = bs.workspace_revision
      AND home_wg.revoked_at IS NULL
      AND bs.attestation->>'workspace_id' = home_wg.id
      AND bs.attestation->>'root_ref' = home_wg.root_ref
      AND bs.attestation->>'root_fingerprint' = pg_catalog.encode(home_wg.root_fingerprint, 'hex')
      AND bs.attestation->>'binding_scope' = home_wg.binding_scope
      AND imach.providers ? (bs.attestation->>'provider')
      AND mach.kind = 'machine'
      AND mach.revoked_at IS NULL
      AND mach.generation = bs.machine_generation
      AND (
          (v_workspace IS NOT NULL AND eff_wg.project_id = project
              AND (eff_wg.id = home_wg.id OR checklist.container_scope(home_wg.binding_scope)))
          OR (v_workspace IS NULL AND imach.all_projects AND mach_proj.workspace_id IS NULL
              AND checklist.container_scope(home_wg.binding_scope)
              AND checklist.live_object_project(issuer, project))
      )
      AND (NOT needs_write OR eff_wg.permission = 'write')
      AND checklist.capability_allows(mach_proj.capabilities, action, true)
      AND (
          (bs.attestation->'roles' ? required_role
              AND checklist.broker_capability_allows(bs.attestation->'capabilities', bs.owner_capabilities, action, v_worker)
              AND checklist.capability_allows(sess_proj.capabilities, action, v_worker)
              AND checklist.capability_allows(wg_cap.capabilities, action, v_worker))
          OR (required_role IN ('reviewer', 'orchestrator')
              AND bs.attestation->'roles' ? 'worker'
              AND action <> 'full'
              AND (CASE WHEN action = 'codex_handoff_report' THEN bs.attestation->'capabilities'
                        ELSE COALESCE(bs.owner_capabilities, bs.attestation->'capabilities') END) = '["full"]'
              AND sess_proj.capabilities = '["full"]'
              AND wg_cap.capabilities = '["full"]')
      )
    FOR SHARE OF sess, home_wg, mach, imach, mach_home, sess_home, eff_wg, wg_cap, mach_proj;
    IF FOUND THEN RETURN NEXT; END IF;
END
$$;

CREATE OR REPLACE FUNCTION checklist.fence_object_copy() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
DECLARE
    target record;
    required_role text;
BEGIN
    SELECT o.project_id, o.ticket_id, o.object_series_id, i.kind INTO STRICT target
    FROM checklist.objects o JOIN checklist.issuer_bindings i ON i.id = NEW.issuer_id
    WHERE o.id = NEW.object_id;
    required_role := checklist.effective_object_role(NEW.issuer_id, target.project_id, NEW.capability);
    PERFORM 1 FROM checklist.object_authority(
        NEW.issuer_id, target.project_id, target.kind IN ('owner_device', 'browser_reader'), required_role, NEW.capability, true
    ) a
    WHERE a.principal = NEW.principal AND a.issuer_generation = NEW.issuer_generation
      AND a.grant_generation = NEW.grant_generation AND a.epoch = NEW.authority_epoch
      AND a.incarnation = NEW.incarnation;
    IF NOT FOUND THEN RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'object copy authority changed'; END IF;
    IF checklist.effective_object_role(NEW.issuer_id, target.project_id, NEW.capability) <> required_role THEN
        RAISE EXCEPTION USING ERRCODE = '42501', MESSAGE = 'object copy authority changed';
    END IF;
    PERFORM checklist.enforce_object_copy_target(
        target.project_id, target.ticket_id, target.object_series_id, NEW.ticket_revision, NEW.previous_object_id
    );
    RETURN NEW;
END
$$;
