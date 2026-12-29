UPDATE checklist.issuer_bindings SET revoked_at=clock_timestamp() WHERE revoked_at IS NULL;
UPDATE checklist.issuer_keys SET revoked_at=clock_timestamp() WHERE revoked_at IS NULL;
UPDATE checklist.auth_tokens SET revoked_at=clock_timestamp() WHERE revoked_at IS NULL;
UPDATE checklist.identity_token_families SET revoked_at=clock_timestamp() WHERE revoked_at IS NULL;
UPDATE checklist.auth_enrollments SET used_at=clock_timestamp() WHERE used_at IS NULL;
UPDATE checklist.auth_challenges SET used_at=clock_timestamp() WHERE used_at IS NULL;
UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE revoked_at IS NULL;
-- The same moment as the issuer's revocation: the owner's own revocation of a container
-- folder has another one and keeps blocking the folder (CL-1027).
UPDATE checklist.workspace_grants w SET revoked_at=m.revoked_at
    FROM checklist.issuer_bindings m WHERE m.id=w.machine_id AND w.revoked_at IS NULL;
UPDATE checklist.sessions SET state='fenced',authorization_generation=authorization_generation+1
    WHERE state='active';
UPDATE checklist.session_projects SET status='fenced',generation=generation+1
    WHERE status='active';
UPDATE checklist.attempts SET state=CASE WHEN state='active' THEN 'fenced' ELSE state END,
    token_verifier=NULL,token_epoch=token_epoch+1
    WHERE state='active' OR token_verifier IS NOT NULL;
UPDATE checklist.worker_jobs SET state='suspended',lease_owner=NULL,lease_until=NULL,
    last_error_code='STORE_RECOVERED' WHERE state IN ('ready','leased');
UPDATE checklist.deliveries SET state='quarantined'
    WHERE state NOT IN ('acknowledged','quarantined');
