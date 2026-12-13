SELECT jsonb_build_object('revision',h.revision,'designation',
                    CASE WHEN d.id IS NULL THEN NULL ELSE jsonb_strip_nulls(jsonb_build_object(
                        'id',d.id,'session_id',d.session_id,'home_project_id',d.home_project_id,
                        'generation',d.generation,'session_generation',d.session_generation,
                        'label',COALESCE(NULLIF(s.details->>'label',''),d.session_id::text),
                        'active',COALESCE(s.state IN ('active','connected') AND s.ended_at IS NULL
                          AND s.authorization_generation=d.session_generation AND i.id IS NOT NULL,false),
                        'owner_confirmation',CASE WHEN applied.answer_text IS NOT NULL THEN jsonb_build_object(
                          'source','owner_answer','request_id',r.id,'response_id',rr.id,
                          'answer_text',applied.answer_text,'answered_at',rr.created_at) END))
                    END)
             FROM checklist.orchestrator_head h LEFT JOIN checklist.orchestrator_designations d
               ON d.id=h.current_designation_id AND d.current
             LEFT JOIN checklist.sessions s ON s.id=d.session_id
             LEFT JOIN checklist.issuer_bindings i ON i.id=s.id AND i.generation=d.session_generation AND i.revoked_at IS NULL
             LEFT JOIN checklist.human_requests r ON r.project_id=d.answer_project_id AND r.id=d.request_id
             LEFT JOIN checklist.request_responses rr ON rr.project_id=r.project_id AND rr.request_id=r.id
               AND rr.id=d.response_id AND rr.proof_id=d.owner_proof_id AND rr.origin='owner_verified'
             LEFT JOIN LATERAL (
               SELECT e.payload->>'answer_text' AS answer_text
               FROM checklist.events e WHERE e.project_id=r.project_id AND e.entity_id=COALESCE(r.task_id,d.session_id)
                 AND e.kind='checklist_orchestrator_answer_applied'
                 AND e.payload @> jsonb_build_object('request_id',r.id,'response_id',rr.id,'session_id',d.session_id)
               ORDER BY e.seq DESC LIMIT 1
             ) applied ON true
