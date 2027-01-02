SELECT COALESCE(t.kind, 'work'), p.details->'pinned_decisions',
       COALESCE((SELECT jsonb_agg(tt.tag_id ORDER BY tt.tag_id)
                 FROM checklist.ticket_tags tt
                 WHERE tt.project_id=$1 AND tt.ticket_id=$2), '[]'::jsonb),
       (SELECT jsonb_build_object('id',e.id,'key',e.key,'revision',e.revision)
        FROM checklist.epics e WHERE e.project_id=$1 AND e.id=t.epic_id AND NOT e.archived),
       ARRAY(
           SELECT jsonb_build_object('relation',link.relation,'relation_id',link.id,
                                     'task_id',t.id,'key',t.key,'revision',t.revision)
           FROM (
               SELECT id,relation,source_task_id AS other FROM checklist.relations
               WHERE project_id=$1 AND target_task_id=$2 AND relation='parent_child'
                 AND state='active' AND details='{}'::jsonb
               UNION ALL
               SELECT id,relation,target_task_id FROM checklist.relations
               WHERE project_id=$1 AND source_task_id=$2 AND relation='follow_up_of'
                 AND state='active' AND details='{}'::jsonb
           ) link JOIN checklist.tickets t ON t.project_id=$1 AND t.id=link.other
           WHERE NOT (t.purged OR t.trashed OR t.archived)
             AND t.details->>'disposition' IS DISTINCT FROM 'superseded'
           ORDER BY link.relation,link.id LIMIT 11
       ),
       ARRAY(
           SELECT jsonb_build_object(
               'finding_id',f.id,'gate',f.gate,'review_id',r.id,'manifest_id',m.id,
               'attempt_id',m.attempt_id,'verdict',r.verdict,'observed_at',r.created_at,
               'reason',left(f.details->>'description',400),
               'retry_when',NULLIF(left(split_part(f.details->>'description', E'\nRetry when: ',2),240),''),
               'approach',left(a.details->>'final_report',240),
               'evidence_sha256',encode(m.digest,'hex'),
               'status',CASE WHEN m.id=latest.id AND
                  COALESCE(t.details->>'acceptance_revision','1')=m.acceptance_revision::text
                  THEN 'open_on_last_submission' ELSE 'prior_inputs' END)
           FROM checklist.findings f
           JOIN checklist.reviews r ON r.project_id=$1 AND r.task_id=$2 AND r.id=f.first_review_id AND r.gate=f.gate
           JOIN checklist.manifests m ON m.project_id=$1 AND m.task_id=$2 AND m.id=r.manifest_id
           LEFT JOIN checklist.attempts a ON a.project_id=$1 AND a.task_id=$2 AND a.id=m.attempt_id AND a.phase='implementation'
           JOIN checklist.tickets t ON t.project_id=$1 AND t.id=$2
           CROSS JOIN (SELECT id FROM checklist.manifests WHERE project_id=$1 AND task_id=$2
                       ORDER BY created_at DESC,id DESC LIMIT 1) latest
           WHERE f.project_id=$1 AND f.task_id=$2 AND f.state='open' AND f.severity<>'advice'
             AND (r.verdict IN ('reject','evidence_missing','not_run')
                  OR (r.verdict='blocked' AND r.details->>'blocked_on'='implementation'))
           ORDER BY (m.id=latest.id) DESC,f.created_at DESC,f.id LIMIT 3
       )
FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
WHERE t.project_id=$1 AND t.id=$2 AND NOT (t.purged OR t.trashed OR t.archived)
  AND t.details->>'disposition' IS DISTINCT FROM 'superseded'
