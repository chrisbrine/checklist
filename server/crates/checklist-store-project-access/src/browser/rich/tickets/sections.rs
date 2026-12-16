use super::*;

pub(in crate::browser::rich) async fn section(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
) -> Result<Vec<Value>, Error> {
    use ReadKind::*;
    let statement = match scope.kind {
        Attempts => ATTEMPTS,
        Review => REVIEW,
        Relations => RELATIONS,
        Attachments => ATTACHMENTS,
        _ => return Err(Error::InvalidInput),
    };
    let rows = pages::ticket_rows(db, scope, window, statement).await?;
    rows.into_iter()
        .map(|row| match scope.kind {
            Attempts => typed!(Attempt, row),
            Review => typed!(ReviewRow, row),
            Relations => typed!(Relation, row),
            Attachments => typed!(Attachment, row),
            _ => Err(Error::InvalidInput),
        })
        .collect()
}

const ATTEMPTS: &str =
    "SELECT jsonb_build_object('id',a.id,'project_id',a.project_id,'task_id',a.task_id,'revision',a.revision::text,
      'phase',a.phase,'state',a.state,'parent_attempt_id',a.parent_attempt_id,
      'last_checkpoint_at',a.details->>'last_checkpoint','holder',COALESCE(a.details->>'actor_display',s.details->>'label'),
      'checkpoint',COALESCE(a.details->>'progress',a.details->>'checkpoint_summary'),'outcome',a.details->>'outcome','started_at',a.started_at,'ended_at',a.ended_at)
     FROM checklist.attempts a LEFT JOIN checklist.sessions s ON s.id=a.session_id
     WHERE a.project_id=$1 AND a.task_id=$2 ORDER BY a.started_at DESC NULLS LAST,a.id LIMIT $3 OFFSET $4";

const REVIEW: &str =
    "WITH gates AS (
       SELECT r.*,encode(m.digest,'hex') AS sha,latest.verdict,latest.id AS verdict_id
       FROM checklist.review_requests r JOIN checklist.manifests m ON (m.project_id,m.task_id,m.id)=(r.project_id,r.task_id,r.manifest_id)
       LEFT JOIN LATERAL (
         SELECT v.id,v.verdict FROM checklist.reviews v
         WHERE (v.project_id,v.task_id,v.review_request_id)=(r.project_id,r.task_id,r.id)
         ORDER BY v.created_at DESC,v.id DESC LIMIT 1
       ) latest ON true WHERE r.project_id=$1 AND r.task_id=$2
     ), units AS (
       SELECT g.created_at,g.id AS gate_id,0 AS position,g.id,jsonb_build_object('kind','gate',
         'id',g.id,'project_id',g.project_id,'task_id',g.task_id,'revision',g.revision::text,
         'gate',g.gate,'manifest_id',g.manifest_id,'sha256',g.sha,'state',g.state,'verdict',g.verdict,'verdict_id',g.verdict_id) AS row FROM gates g
       UNION ALL
       SELECT g.created_at,g.id,1,f.id,jsonb_build_object('kind','finding','id',f.id,'project_id',f.project_id,
         'task_id',f.task_id,'revision',f.revision::text,'gate',f.gate,'request_id',g.id,
         'manifest_id',g.manifest_id,'sha256',g.sha,'severity',f.severity,'disposition',f.state,
         'parent_gate',jsonb_build_object('id',g.id,'project_id',g.project_id,'task_id',g.task_id,
           'gate',g.gate,'manifest_id',g.manifest_id,'sha256',g.sha),
         'text',COALESCE(f.details->>'text',f.details->>'description',f.details->>'title',''))
       FROM gates g JOIN checklist.reviews v ON (v.project_id,v.task_id,v.review_request_id)=(g.project_id,g.task_id,g.id)
       JOIN checklist.findings f ON (f.project_id,f.task_id,f.first_review_id)=(v.project_id,v.task_id,v.id)
     ) SELECT row FROM units ORDER BY created_at DESC,gate_id,position,id LIMIT $3 OFFSET $4";

const RELATIONS: &str =
    "WITH matched AS (
       SELECT r.* FROM checklist.relations r WHERE r.project_id=$1 AND r.source_task_id=$2
       UNION ALL
       SELECT r.* FROM checklist.relations r
       WHERE r.project_id=$1 AND r.target_task_id=$2 AND r.source_task_id IS DISTINCT FROM $2
     )
     SELECT jsonb_build_object('id',r.id,'project_id',r.project_id,'task_id',$2::text,
       'revision',r.revision::text,'relation',r.relation,'source_id',r.source_task_id,'target_id',r.target_task_id,
       'target_key',target.key,'required',r.required,'state',r.state)
     FROM matched r
     JOIN checklist.tickets source ON (source.project_id,source.id)=(r.project_id,r.source_task_id)
     JOIN checklist.tickets target ON (target.project_id,target.id)=(r.project_id,r.target_task_id)
     WHERE NOT source.trashed AND NOT source.purged AND NOT target.trashed AND NOT target.purged
     ORDER BY r.created_at DESC NULLS LAST,r.id LIMIT $3 OFFSET $4";

const ATTACHMENTS: &str =
    "SELECT jsonb_build_object('id',a.id,'project_id',a.project_id,'task_id',a.task_id,
      'version',COALESCE(original.object_version,a.revision)::text,'sha256',encode(COALESCE(original.sha256,a.sha256),'hex'),
      'media_type',CASE WHEN a.details->>'content_type' IN ('image/png','image/jpeg','image/webp',
         'image/gif','application/pdf','text/plain','audio/mpeg','video/mp4','video/webm','audio/wav','audio/ogg')
         THEN a.details->>'content_type' ELSE 'application/octet-stream' END,
      'display_name',a.name,'availability',a.availability,'preview_available',preview.version IS NOT NULL,
      'preview',CASE WHEN preview.version IS NOT NULL THEN
         jsonb_build_object('version',preview.version,'sha256',preview.sha256) END)
     FROM checklist.attachments a LEFT JOIN LATERAL (
        SELECT o.object_version,o.sha256 FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
        WHERE (r.project_id,r.ticket_id,r.ref_id)=(a.project_id,a.task_id,a.id) AND r.ref_kind='attachment'
          AND r.representation='original' AND r.active AND o.state='available'
          AND o.project_id=r.project_id AND o.ticket_id=r.ticket_id
          AND o.bucket_role='managed' AND o.provider_version IS NULL
        ORDER BY o.object_version DESC,o.id LIMIT 1
     ) original ON true
     LEFT JOIN LATERAL (
        SELECT o.object_version::text AS version,encode(o.sha256,'hex') AS sha256
        FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
        WHERE (r.project_id,r.ticket_id,r.ref_id)=(a.project_id,a.task_id,a.id) AND r.ref_kind='attachment'
          AND r.representation='preview' AND r.active AND o.state='available'
          AND o.project_id=r.project_id AND o.ticket_id=r.ticket_id
          AND o.bucket_role='managed' AND o.provider_version IS NULL
        ORDER BY o.object_version DESC,o.id LIMIT 1
     ) preview ON true WHERE a.project_id=$1 AND a.task_id=$2 AND NOT a.unlinked ORDER BY a.id LIMIT $3 OFFSET $4";
