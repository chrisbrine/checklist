-- O(1) project validator state for native Read::Projects and owner Read::Tickets (CL-694 S2/S3).
-- $1 project_ids, $2 include_archived, $3 include_full, $4 include_workspace.
SELECT p.id::text AS id,
       p.revision::bigint AS revision,
       p.archived AS archived,
       CASE WHEN $3 AND jsonb_typeof(p.details->'icon_asset')='object' THEN
         (SELECT count(*)=1 FROM (
            SELECT 1 FROM checklist.object_references r
            JOIN checklist.objects o ON o.id=r.object_id
            WHERE r.project_id=p.id AND r.ref_id=p.id AND r.ref_kind='project'
              AND r.representation='icon' AND r.ticket_id IS NULL AND r.active
              AND o.project_id=p.id AND o.ticket_id IS NULL AND o.kind='project_icon'
              AND o.state='available' AND o.bucket_role='managed'
              AND o.provider_version IS NULL AND o.size>0
            LIMIT 2
          ) candidate)
       ELSE false END AS icon_ok,
       CASE WHEN $3 THEN p.next_ticket_number::bigint ELSE 0::bigint END AS next_number,
       CASE WHEN $3 THEN p.next_epic_number::bigint ELSE 0::bigint END AS next_epic_number,
       CASE WHEN $3 THEN p.next_triage_number::bigint ELSE 0::bigint END AS next_triage_number,
       CASE WHEN $3 AND $4 THEN (
         SELECT w.label FROM checklist.owner_workspaces w
         JOIN checklist.issuer_bindings m ON m.id=w.machine_id AND m.generation=w.machine_generation
         JOIN checklist.project_grants g ON g.project_id=w.project_id AND g.issuer_id=m.id
             AND g.generation=w.machine_grant_generation
         JOIN checklist.issuer_keys k ON k.issuer_id=m.id AND k.generation=m.generation
             AND k.purpose='machine_attestation' AND k.revoked_at IS NULL
         CROSS JOIN checklist.installation i
         WHERE w.project_id=p.id AND m.kind='machine' AND m.revoked_at IS NULL
           AND g.revoked_at IS NULL
           AND (w.incarnation,w.authority_epoch)=(i.incarnation,i.authority_epoch)
         LIMIT 1
       ) END AS workspace_label
FROM checklist.projects p
WHERE p.id=ANY($1::text[]) AND ($2 OR NOT p.archived)
ORDER BY p.id
