ALTER TABLE checklist.issuer_bindings
    DROP CONSTRAINT issuer_bindings_kind_check,
    ADD CONSTRAINT issuer_bindings_kind_check
        CHECK (kind IN ('owner_device','agent_session','machine','browser_reader'));

ALTER TABLE checklist.issuer_keys
    DROP CONSTRAINT issuer_keys_purpose_check,
    ADD CONSTRAINT issuer_keys_purpose_check
        CHECK (purpose IN ('owner_signing','owner_transport','machine_attestation','browser_gateway_signing'));

ALTER TABLE checklist.auth_tokens
    DROP CONSTRAINT auth_tokens_audience_check,
    ADD CONSTRAINT auth_tokens_audience_check
        CHECK (audience IN ('owner','agent','machine','hook','browser'));

ALTER TABLE checklist.auth_enrollments
    DROP CONSTRAINT auth_enrollments_target_key_purpose_check,
    DROP CONSTRAINT auth_enrollments_check,
    ADD CONSTRAINT auth_enrollments_target_key_purpose_check
        CHECK (target_key_purpose IN ('owner_signing','owner_transport','machine_attestation','browser_gateway_signing')),
    ADD CONSTRAINT auth_enrollments_check
        CHECK ((purpose IN ('first_owner','additional_owner','owner_recovery','owner_key_rotation')
                AND target_key_purpose IN ('owner_signing','owner_transport'))
            OR (purpose IN ('machine_enroll','machine_key_rotation') AND target_key_purpose = 'machine_attestation')
            OR (purpose = 'browser_gateway_enroll' AND target_key_purpose = 'browser_gateway_signing'));

ALTER TABLE checklist.auth_challenges
    ADD CONSTRAINT auth_challenges_browser_gateway_pair_check
        CHECK ((purpose = 'browser_gateway_pair') = COALESCE(enrollment_purpose = 'browser_gateway_enroll', false));

CREATE TABLE checklist.identity_browser_readers (
    issuer_id checklist.entity_id PRIMARY KEY REFERENCES checklist.issuer_bindings,
    login text NOT NULL CHECK (pg_catalog.octet_length(login) BETWEEN 1 AND 128
        AND login COLLATE pg_catalog."C" ~ '^[!-~]+$' AND pg_catalog.strpos(login, ',') = 0),
    web_origin text NOT NULL,
    approval_id uuid NOT NULL UNIQUE REFERENCES checklist.auth_enrollments(id)
);

REVOKE ALL ON TABLE checklist.identity_browser_readers FROM PUBLIC;

-- NOTIFY is delivered only when the authority change commits.
CREATE FUNCTION checklist.notify_browser_authority() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    PERFORM pg_catalog.pg_notify('checklist_browser_authority', '');
    RETURN NULL;
END;
$$;
REVOKE ALL ON FUNCTION checklist.notify_browser_authority() FROM PUBLIC;

CREATE TRIGGER browser_issuer_authority AFTER UPDATE OF generation, revoked_at
    ON checklist.issuer_bindings FOR EACH ROW
    WHEN (OLD.kind = 'browser_reader') EXECUTE FUNCTION checklist.notify_browser_authority();

CREATE TRIGGER browser_key_authority AFTER UPDATE OF revoked_at
    ON checklist.issuer_keys FOR EACH ROW
    WHEN (OLD.purpose = 'browser_gateway_signing') EXECUTE FUNCTION checklist.notify_browser_authority();

CREATE TRIGGER browser_token_authority AFTER UPDATE OF used_at, revoked_at
    ON checklist.auth_tokens FOR EACH ROW
    WHEN (OLD.audience = 'browser') EXECUTE FUNCTION checklist.notify_browser_authority();

CREATE FUNCTION checklist.notify_browser_grant_authority() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF EXISTS (SELECT FROM checklist.identity_browser_readers WHERE issuer_id = COALESCE(NEW.issuer_id, OLD.issuer_id)) THEN
        PERFORM pg_catalog.pg_notify('checklist_browser_authority', '');
    END IF;
    RETURN NULL;
END;
$$;
REVOKE ALL ON FUNCTION checklist.notify_browser_grant_authority() FROM PUBLIC;

CREATE TRIGGER browser_grant_authority AFTER INSERT OR UPDATE OR DELETE
    ON checklist.project_grants FOR EACH ROW
    EXECUTE FUNCTION checklist.notify_browser_grant_authority();

CREATE TRIGGER browser_family_authority AFTER UPDATE OF revoked_at
    ON checklist.identity_token_families FOR EACH ROW
    EXECUTE FUNCTION checklist.notify_browser_grant_authority();

CREATE TRIGGER browser_installation_authority AFTER UPDATE OF authority_epoch, incarnation, admission_mode
    ON checklist.installation FOR EACH STATEMENT EXECUTE FUNCTION checklist.notify_browser_authority();

CREATE TRIGGER browser_project_authority AFTER UPDATE OF archived
    ON checklist.projects FOR EACH ROW
    WHEN (OLD.archived IS DISTINCT FROM NEW.archived) EXECUTE FUNCTION checklist.notify_browser_authority();

ALTER TABLE checklist.identity_challenge_bindings
    ADD COLUMN browser_session_digest checklist.sha256_digest;
