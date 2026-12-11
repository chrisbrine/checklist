ALTER TABLE checklist.owner_proofs
    ADD COLUMN proof_kind text NOT NULL DEFAULT 'owner_device'
        CHECK (proof_kind IN ('owner_device', 'browser_authelia_session'));

-- The previous migrations constrain enrollment bindings and leave purpose open.
-- Retain those checks and enumerate all purposes emitted by the identity store.
ALTER TABLE checklist.auth_challenges
    ADD CONSTRAINT auth_challenges_purpose_check
        CHECK (purpose IN ('owner_pair', 'machine_pair', 'owner_command', 'owner_reauth',
                           'agent_enroll', 'agent_project_setup', 'token_refresh',
                           'owner_recovery', 'browser_gateway_pair', 'browser_session_owner'));
