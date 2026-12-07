SELECT encode(sha256(convert_to(jsonb_build_array(
    (SELECT jsonb_agg(to_jsonb(i) ORDER BY i.id) FROM checklist.issuer_bindings i),
    (SELECT jsonb_agg(to_jsonb(k) ORDER BY k.issuer_id,k.generation,k.purpose) FROM checklist.issuer_keys k),
    (SELECT jsonb_agg(to_jsonb(t)-'verifier' ORDER BY t.id) FROM checklist.auth_tokens t),
    (SELECT jsonb_agg(to_jsonb(t) ORDER BY t.id) FROM checklist.identity_token_families t),
    (SELECT jsonb_agg(to_jsonb(w) ORDER BY w.id) FROM checklist.workspace_grants w),
    (SELECT jsonb_agg(to_jsonb(c) ORDER BY c.workspace_id) FROM checklist.identity_workspace_capabilities c),
    (SELECT jsonb_agg(to_jsonb(g) ORDER BY g.project_id,g.issuer_id) FROM checklist.project_grants g),
    (SELECT jsonb_agg(to_jsonb(s) ORDER BY s.id) FROM checklist.sessions s),
    (SELECT jsonb_agg(to_jsonb(s) ORDER BY s.session_id) FROM checklist.identity_broker_sessions s),
    (SELECT jsonb_agg(to_jsonb(s) ORDER BY s.project_id,s.session_id) FROM checklist.session_projects s),
    (SELECT jsonb_agg(to_jsonb(a)-'token_verifier' ORDER BY a.project_id,a.id) FROM checklist.attempts a)
)::text,'UTF8')),'hex')::text
