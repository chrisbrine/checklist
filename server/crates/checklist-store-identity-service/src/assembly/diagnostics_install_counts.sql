SELECT jsonb_build_object(
 'task',(SELECT count(*) FROM checklist.tickets),
 'status',(SELECT count(*) FROM checklist.statuses),
 'tag',(SELECT count(*) FROM checklist.tags),
 'epic',(SELECT count(*) FROM checklist.epics),
 'triage',(SELECT count(*) FROM checklist.triages),
 'attempt',(SELECT count(*) FROM checklist.attempts),
 'relation',(SELECT count(*) FROM checklist.relations),
 'event',COALESCE((SELECT sum(event_count)::bigint FROM checklist.event_fence_counters WHERE family=''),0),
 'batch',(SELECT count(*) FROM checklist.batches),
 'manifest',(SELECT count(*) FROM checklist.manifests),
 'review_request',(SELECT count(*) FROM checklist.review_requests),
 'review',(SELECT count(*) FROM checklist.reviews),
 'finding',(SELECT count(*) FROM checklist.findings),
 'request',(SELECT count(*) FROM checklist.human_requests),
 'message',(SELECT GREATEST(pg_stat_get_live_tuples(c.oid),COALESCE(NULLIF(c.reltuples,-1)::bigint,0))
            FROM pg_catalog.pg_class c WHERE c.oid='checklist.messages'::regclass),
 'attachment',(SELECT GREATEST(pg_stat_get_live_tuples(c.oid),COALESCE(NULLIF(c.reltuples,-1)::bigint,0))
               FROM pg_catalog.pg_class c WHERE c.oid='checklist.attachments'::regclass),
 'session',(SELECT count(*) FROM checklist.sessions))
