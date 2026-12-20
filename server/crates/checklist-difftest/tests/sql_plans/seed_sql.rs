/// Partition DDL and production-shaped bulk seed SQL (run under `session_replication_role = replica`).
/// Real rows populate every table and partition with production distributions (3-month events
/// with NULL entity_kind in Oct/Nov and 54% of Dec, 97% 'objects' storage_job_items, 99.9%
/// terminal operations), then `ANALYZE` + `pg_restore_relation_stats` + `pg_restore_attribute_stats`
/// restore exact production tuple counts and column statistics.
pub(super) const EVENT_PARTITIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS checklist.events_2026_10 PARTITION OF checklist.events FOR VALUES FROM ('2026-10-01 00:00:00+00') TO ('2026-11-01 00:00:00+00')",
    "CREATE TABLE IF NOT EXISTS checklist.events_2026_11 PARTITION OF checklist.events FOR VALUES FROM ('2026-11-01 00:00:00+00') TO ('2026-12-01 00:00:00+00')",
    "CREATE TABLE IF NOT EXISTS checklist.events_2026_12 PARTITION OF checklist.events FOR VALUES FROM ('2026-12-01 00:00:00+00') TO ('2027-01-01 00:00:00+00')",
    "CREATE TABLE IF NOT EXISTS checklist.events_2027_01 PARTITION OF checklist.events FOR VALUES FROM ('2027-01-01 00:00:00+00') TO ('2027-02-01 00:00:00+00')",
    "CREATE TABLE IF NOT EXISTS checklist.events_2027_02 PARTITION OF checklist.events FOR VALUES FROM ('2027-02-01 00:00:00+00') TO ('2027-03-01 00:00:00+00')",
];

pub(super) const SEED_STATEMENTS: &[(&str, &str)] = &[
    (
        "projects",
        "INSERT INTO checklist.projects (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
         SELECT 'p'||g,1,'Project '||g,'P'||g,'owner_only',1,1,1,1,30,500,50,50
         FROM generate_series(1, 20) g",
    ),
    (
        "epics",
        "INSERT INTO checklist.epics (project_id,id,key,revision,name)
         SELECT 'p'||(1+(g%20)),'e'||g,'E'||g,1,'Epic '||g
         FROM generate_series(1, 200) g",
    ),
    (
        "tickets",
        "INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,status_id,title,kind,readiness,priority,sort_order,storage_order,archived,trashed,purged,created_at,updated_at)
         SELECT 'p'||(1+(g%20)),'t'||g,'K-'||g,1,'e'||(1+(g%200)),'st-'||(g%5),'Ticket '||g,'task','ready','medium',g,g,
                (g%20=0),(g%50=0),false,'2026-12-16 00:00:00+00'::timestamptz-interval '10 days','2026-12-16 00:00:00+00'::timestamptz
         FROM generate_series(1, 2421) g",
    ),
    (
        "sessions",
        "INSERT INTO checklist.sessions (id,revision,principal,machine_id,provider,authorization_generation,state,last_seen,ended_at)
         SELECT 's'||g,1,'u'||(g%40),'m'||(g%15),'codex',1,
                CASE WHEN g<=120 THEN 'active' ELSE 'ended' END,
                '2026-12-16 00:00:00+00'::timestamptz-(g||' minutes')::interval,
                CASE WHEN g<=120 THEN NULL ELSE '2026-12-16 00:00:00+00'::timestamptz-(g||' minutes')::interval END
         FROM generate_series(1, 3937) g",
    ),
    (
        "session_projects",
        "INSERT INTO checklist.session_projects (project_id,session_id,generation,status,inbox_ordinal)
         SELECT 'p'||(1+(g%20)),'s'||(1+(g%3937)),1,'active',g
         FROM generate_series(1, 8456) g ON CONFLICT DO NOTHING",
    ),
    (
        "agents_roster_sessions",
        "INSERT INTO checklist.agents_roster_sessions (project_id,session_id,machine_id,is_current,verified_seen,item)
         SELECT 'p'||(1+(g%20)),'s'||(1+(g%3937)),'m'||(g%15),(g%30=0),'2026-12-16 00:00:00+00'::timestamptz-((g%100)||' minutes')::interval,'{}'::jsonb
         FROM generate_series(1, 8456) g ON CONFLICT DO NOTHING",
    ),
    (
        "events_2026_10",
        "INSERT INTO checklist.events (seq,occurred_at,id,project_id,entity_id,actor,kind,entity_kind,visibility,payload)
         SELECT g,'2026-10-01 00:00:00+00'::timestamptz + ((g % 2500000) || ' seconds')::interval,
                'ev10-'||g,'p'||(1+(g%20)),'t'||(1+(g%2421)),'s'||(1+(g%100)),
                CASE WHEN g%5=0 THEN 'message_sent' ELSE 'task_updated' END,NULL,'project','{}'::jsonb
         FROM generate_series(1, 55000) g",
    ),
    (
        "events_2026_11",
        "INSERT INTO checklist.events (seq,occurred_at,id,project_id,entity_id,actor,kind,entity_kind,visibility,payload)
         SELECT 55000+g,'2026-11-01 00:00:00+00'::timestamptz + ((g % 2500000) || ' seconds')::interval,
                'ev11-'||g,'p'||(1+(g%20)),'t'||(1+(g%2421)),'s'||(1+(g%100)),
                CASE WHEN g%5=0 THEN 'message_sent' ELSE 'task_updated' END,NULL,'project','{}'::jsonb
         FROM generate_series(1, 85000) g",
    ),
    (
        "events_2026_12",
        "INSERT INTO checklist.events (seq,occurred_at,id,project_id,entity_id,actor,kind,entity_kind,visibility,payload)
         SELECT 140000+g,'2026-12-01 00:00:00+00'::timestamptz + ((g % 1300000) || ' seconds')::interval,
                'ev12-'||g,'p'||(1+(g%20)),'t'||(1+(g%2421)),'s'||(1+(g%100)),
                CASE WHEN g%5=0 THEN 'message_sent' ELSE 'task_updated' END,
                CASE WHEN g%100 < 54 THEN NULL WHEN g%5=0 THEN 'message' ELSE 'ticket' END,'project','{}'::jsonb
         FROM generate_series(1, 15000) g",
    ),
    (
        "event_ids",
        "INSERT INTO checklist.event_ids (id,seq,occurred_at)
         SELECT 'ev-'||g,g,'2026-11-01 00:00:00+00'::timestamptz + (g || ' seconds')::interval
         FROM generate_series(1, 30000) g",
    ),
    (
        "objects",
        "INSERT INTO checklist.objects (id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,bucket_role,object_key,display_name,size,sha256,state,created_at,updated_at)
         SELECT ('00000000-0000-4000-8000-'||lpad(to_hex(g),12,'0'))::uuid,
                ('00000000-0000-4000-9000-'||lpad(to_hex(g),12,'0'))::uuid,
                'p'||(1+(g%20)),'t'||(1+(g%2421)),'attachment',1,1,'b','managed','k/'||g,'f'||g,128,
                decode(repeat('01',32),'hex'),'available','2026-12-16 00:00:00+00'::timestamptz,'2026-12-16 00:00:00+00'::timestamptz
         FROM generate_series(1, 30000) g",
    ),
    (
        "object_references",
        "INSERT INTO checklist.object_references (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active,linked_at)
         SELECT ('00000000-0000-4000-8000-'||lpad(to_hex(1+(g%30000)),12,'0'))::uuid,
                'attachment','att-'||g,'primary','p'||(1+(g%20)),'t'||(1+(g%2421)),true,'2026-12-16 00:00:00+00'::timestamptz
         FROM generate_series(1, 35000) g",
    ),
    (
        "backup_capture_locators",
        "INSERT INTO checklist.backup_capture_locators (backup_id,object_id,size,sha256,locator)
         SELECT 'bk-'||(1+(g%30)),('00000000-0000-4000-8000-'||lpad(to_hex(1+(g%30000)),12,'0'))::uuid,
                128,decode(repeat('02',32),'hex'),'{}'::jsonb
         FROM generate_series(1, 40000) g ON CONFLICT DO NOTHING",
    ),
    (
        "backup_objects",
        "INSERT INTO checklist.backup_objects (backup_id,object_id,sha256,size,locator,verified_at)
         SELECT 'bk-'||(1+(g%20)),('00000000-0000-4000-8000-'||lpad(to_hex(1+(g%30000)),12,'0'))::uuid,
                decode(repeat('03',32),'hex'),128,'loc/'||g,'2026-12-16 00:00:00+00'::timestamptz
         FROM generate_series(1, 30000) g ON CONFLICT DO NOTHING",
    ),
    (
        "epic_incoming_refs",
        "INSERT INTO checklist.epic_incoming_refs (source_kind,source_id,source_project_id,target)
         SELECT CASE WHEN g%3=0 THEN 'record' ELSE 'event' END,'src-'||g,'p'||(1+(g%20)),'E'||(1+(g%200))
         FROM generate_series(1, 40000) g",
    ),
    // CL-782: the compact L3 layout, so its restored production statistics land on real
    // pages and indexes (fresh identities, so source, target and shape IDs are 1..n).
    (
        "epic_ref_targets",
        "INSERT INTO checklist.epic_ref_targets (target)
         SELECT CASE WHEN g<=200 THEN 'E'||g ELSE 'T'||g END FROM generate_series(1, 40000) g",
    ),
    (
        "epic_ref_shapes",
        "INSERT INTO checklist.epic_ref_shapes (digest,key_strings)
         SELECT sha256(convert_to('shape-'||g,'UTF8')),ARRAY['k'||g] FROM generate_series(1, 40) g;
         INSERT INTO checklist.epic_ref_shape_keys (shape,target)
         SELECT 1+(g%40),201+(g%2000) FROM generate_series(1, 2000) g ON CONFLICT DO NOTHING",
    ),
    (
        "epic_ref_sources",
        "INSERT INTO checklist.epic_ref_sources (source_kind,source_id,source_project_id,shape)
         SELECT CASE WHEN g%3=0 THEN 'record' ELSE 'event' END,'src-'||g,'p'||(1+(g%20)),1+(g%40)
         FROM generate_series(1, 40000) g;
         INSERT INTO checklist.epic_ref_edges (source,target)
         SELECT 1+(g%40000),1+((g*7)%40000) FROM generate_series(1, 80000) g ON CONFLICT DO NOTHING",
    ),
    (
        "storage_jobs",
        "INSERT INTO checklist.storage_jobs (id,project_id,task_id,storage_order,revision,kind,state,item_count,processed_count,created_at,updated_at)
         SELECT 'sj-'||g,'p'||(1+(g%20)),'t'||(1+(g%2421)),g,1,
                CASE WHEN g%4=0 THEN 'ticket_object_delete' ELSE 'backup_capture' END,
                CASE WHEN g<=25 THEN 'running' ELSE 'completed' END,10,10,'2026-12-16 00:00:00+00'::timestamptz,'2026-12-16 00:00:00+00'::timestamptz
         FROM generate_series(1, 20000) g",
    ),
    (
        "storage_job_items",
        "INSERT INTO checklist.storage_job_items (job_id,section,ordinal,object_id,state,descriptor,reference_match)
         SELECT 'sj-'||(1+(g%20000)),CASE WHEN g%100 < 97 THEN 'objects' ELSE 'manifests' END,g,
                ('00000000-0000-4000-8000-'||lpad(to_hex(1+(g%30000)),12,'0'))::uuid,
                CASE WHEN g%200=0 THEN 'pending' ELSE 'done' END,'{}'::jsonb,(g%4<>0)
         FROM generate_series(1, 50000) g",
    ),
    (
        "operations",
        "INSERT INTO checklist.operations (id,principal,command_id,project_id,revision,method,incarnation,intent_digest,state,recoverable,outcome_unknown,removal_scope,captured_removal_epoch,created_at,terminal_at)
         SELECT ('00000000-0000-4000-f000-'||lpad(to_hex(g),12,'0'))::uuid,'u'||(g%40),'cmd-'||g,'p'||(1+(g%20)),1,'task_edit',
                '00000000-0000-4000-a000-000000000001'::uuid,decode(repeat('04',32),'hex'),
                CASE WHEN g<=37 THEN 'queued' ELSE 'succeeded' END,false,false,'project',0,'2026-12-16 00:00:00+00'::timestamptz,
                CASE WHEN g<=37 THEN NULL ELSE '2026-12-16 00:00:00+00'::timestamptz END
         FROM generate_series(1, 37192) g",
    ),
    (
        "commands",
        "INSERT INTO checklist.commands (principal,command_id,project_id,method,digest,incarnation,admitted_at,terminal_at,state,receipt_kind,semantic_committed)
         SELECT 'u'||(g%40),'cmd-'||g,'p'||(1+(g%20)),'task_edit',decode(repeat('05',32),'hex'),
                '00000000-0000-4000-a000-000000000001'::uuid,'2026-12-16 00:00:00+00'::timestamptz,'2026-12-16 00:00:00+00'::timestamptz,'succeeded','command',true
         FROM generate_series(1, 30000) g",
    ),
    (
        "legacy_command_ids",
        "INSERT INTO checklist.legacy_command_ids (command_id)
         SELECT ('00000000-0000-4000-b000-'||lpad(to_hex(g),12,'0'))::uuid FROM generate_series(1, 20000) g",
    ),
    (
        "reservation_path_prefixes",
        "INSERT INTO checklist.reservation_path_prefixes (storage_id,prefix_digest,project_id,attempt_id,ordinal)
         SELECT 'st-'||(g%20),decode(lpad(to_hex(g),64,'0'),'hex'),'p'||(1+(g%20)),'att-'||(g%5000),g%10
         FROM generate_series(1, 20000) g ON CONFLICT DO NOTHING",
    ),
    (
        "messages",
        "INSERT INTO checklist.messages (project_id,id,revision,task_id,author,author_session_id,author_kind,origin,kind,effective_audience,body,storage_order,requires_action,pickup_pending,created_at)
         SELECT 'p'||(1+(g%20)),'msg-'||g,1,'t'||(1+(g%2421)),'s'||(1+(g%100)),'s'||(1+(g%100)),
                'worker','agent','note','all','body '||g,g,(g%10=0),(g%50=0),'2026-12-16 00:00:00+00'::timestamptz-(g||' seconds')::interval
         FROM generate_series(1, 14967) g",
    ),
    (
        "deliveries",
        "INSERT INTO checklist.deliveries (project_id,id,revision,storage_order,message_id,recipient_session_id,recipient_generation,state,created_at,external_outcome)
         SELECT 'p'||(1+(g%20)),'del-'||g,1,g,'msg-'||(1+(g%14967)),'s'||(1+(g%3937)),1,
                CASE WHEN g%50=0 THEN 'pending' ELSE 'acknowledged' END,'2026-12-16 00:00:00+00'::timestamptz,'acknowledged'
         FROM generate_series(1, 20000) g",
    ),
    (
        "agents_received_rows",
        "INSERT INTO checklist.agents_received_rows (project_id,recipient,sort_id,message_id,sort_task,sort_time,visible,receipt)
         SELECT 'p'||(1+(g%20)),'s'||(1+(g%3937)),'d:del-'||g,'msg-'||(1+(g%14967)),'t'||(1+(g%2421)),-g,true,'{}'::jsonb
         FROM generate_series(1, 20000) g",
    ),
    (
        "attachments",
        "INSERT INTO checklist.attachments (project_id,id,revision,task_id,name,mode,availability,sha256,size,created_at)
         SELECT 'p'||(1+(g%20)),'att-'||g,1,'t'||(1+(g%2421)),'file-'||g,'managed','available',decode(repeat('06',32),'hex'),64,'2026-12-16 00:00:00+00'::timestamptz
         FROM generate_series(1, 15000) g",
    ),
    (
        "auth_tokens",
        "INSERT INTO checklist.auth_tokens (id,family_id,issuer_id,issuer_generation,audience,kind,verifier,verifier_version,expires_at,absolute_expires_at)
         SELECT ('00000000-0000-4000-7000-'||lpad(to_hex(g),12,'0'))::uuid,('00000000-0000-4000-6000-'||lpad(to_hex(g%1200),12,'0'))::uuid,
                's'||(1+(g%3937)),1,'agent','access',decode(repeat('07',32),'hex'),1,'2026-12-16 00:00:00+00'::timestamptz+interval '1 hour','2026-12-16 00:00:00+00'::timestamptz+interval '1 day'
         FROM generate_series(1, 15000) g",
    ),
    (
        "auth_challenges",
        "INSERT INTO checklist.auth_challenges (id,issuer_id,purpose,binding_digest,nonce,expires_at,used_at)
         SELECT ('00000000-0000-4000-c000-'||lpad(to_hex(g),12,'0'))::uuid,'u'||(g%40),'owner_reauth',
                decode(repeat('08',32),'hex'),decode(repeat('09',32),'hex'),'2026-12-16 00:00:00+00'::timestamptz+interval '5 minutes',
                CASE WHEN g<=50 THEN NULL ELSE '2026-12-16 00:00:00+00'::timestamptz END
         FROM generate_series(1, 12279) g",
    ),
    (
        "identity_challenge_bindings",
        "INSERT INTO checklist.identity_challenge_bindings (challenge_id,incarnation,authority_epoch,origin,issuer_generation,method)
         SELECT ('00000000-0000-4000-c000-'||lpad(to_hex(g),12,'0'))::uuid,'00000000-0000-4000-a000-000000000001'::uuid,1,'https://example.test',1,'POST /v1/x'
         FROM generate_series(1, 12279) g",
    ),
    (
        "payloads_and_parts",
        "INSERT INTO checklist.payloads (id,bytes,sha256,part_count)
         SELECT ('00000000-0000-4000-d000-'||lpad(to_hex(g),12,'0'))::uuid,16,decode(repeat('0a',32),'hex'),1
         FROM generate_series(1, 3884) g;
         INSERT INTO checklist.payload_parts (payload_id,ordinal,data)
         SELECT ('00000000-0000-4000-d000-'||lpad(to_hex(1+(g%3884)),12,'0'))::uuid,g/3885,E'\\\\x01020304'
         FROM generate_series(1, 9579) g ON CONFLICT DO NOTHING",
    ),
    (
        "medium_tables",
        "INSERT INTO checklist.storage_holds (id,project_id,object_id,revision,kind,state)
         SELECT 'sh-'||g,'p'||(1+(g%20)),('00000000-0000-4000-8000-'||lpad(to_hex(1+(g%30000)),12,'0'))::uuid,1,'read','active'
         FROM generate_series(1, 6168) g;
         INSERT INTO checklist.transfer_grants (id,object_id,method,source_scope,generation,locator,expected_bytes,hold_id,created_at,expires_at,issuer_id,issuer_generation)
         SELECT ('00000000-0000-4000-e000-'||lpad(to_hex(g),12,'0'))::uuid,('00000000-0000-4000-8000-'||lpad(to_hex(1+(g%30000)),12,'0'))::uuid,
                'GET',decode(repeat('0b',32),'hex'),1,'{}'::jsonb,64,'sh-'||g,'2026-12-16 00:00:00+00'::timestamptz,'2026-12-16 00:00:00+00'::timestamptz+interval '2 minutes','s1',1
         FROM generate_series(1, 4605) g;
         INSERT INTO checklist.transfer_admissions (id,grant_id,started_at,deadline)
         SELECT ('00000000-0000-4000-5000-'||lpad(to_hex(g),12,'0'))::uuid,('00000000-0000-4000-e000-'||lpad(to_hex(g),12,'0'))::uuid,'2026-12-16 00:00:00+00'::timestamptz,'2026-12-16 00:00:00+00'::timestamptz+interval '5 minutes'
         FROM generate_series(1, 4186) g;
         INSERT INTO checklist.workflow_records (id,project_id,task_id,family,revision,details)
         SELECT 'wr-'||g,'p'||(1+(g%20)),'t'||(1+(g%2421)),'review',1,'{}'::jsonb FROM generate_series(1, 4862) g;
         INSERT INTO checklist.internal_receipts (id,project_id,family,revision,subject_id,state,details)
         SELECT 'ir-'||g,'p'||(1+(g%20)),'media_delete_wait',1,'t'||(1+(g%2421)),'done','{}'::jsonb FROM generate_series(1, 2274) g;
         INSERT INTO checklist.worker_jobs (id,kind,dedupe_key,project_id,target_id,state,available_at)
         SELECT ('00000000-0000-4000-4000-'||lpad(to_hex(g),12,'0'))::uuid,'operation','dk-'||g,'p'||(1+(g%20)),'t'||(1+(g%2421)),CASE WHEN g<=10 THEN 'ready' ELSE 'complete' END,'2026-12-16 00:00:00+00'::timestamptz
         FROM generate_series(1, 2077) g;
         INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities)
         SELECT 'p'||(1+(g%20)),'s'||(1+(g%3937)),1,'[]'::jsonb FROM generate_series(1, 5475) g ON CONFLICT DO NOTHING;
         INSERT INTO checklist.attempts (project_id,id,revision,task_id,session_id,principal,phase,state)
         SELECT 'p'||(1+(g%20)),'at-'||g,1,'t'||(1+(g%2421)),'s'||(1+(g%3937)),'u'||(g%40),'work','closed'
         FROM generate_series(1, 4994) g;
         INSERT INTO checklist.move_import_rows (part,ordinal,identity,source_order,line)
         SELECT 'records/records--session.ndjson',g,decode(lpad(to_hex(g),64,'0'),'hex'),g,E'\\\\x7b7d' FROM generate_series(1, 20000) g;
         INSERT INTO checklist.move_import_objects (object_key,digest,bytes,verified)
         SELECT 'obj/'||g,decode(repeat('0c',32),'hex'),64,true FROM generate_series(1, 20000) g",
    ),
    (
        "small_seeded_tables",
        "INSERT INTO checklist.manifests (project_id,id,revision,task_id,digest,acceptance_revision,created_at)
         SELECT 'p'||(1+(g%20)),'mf-'||g,1,'t'||(1+(g%2421)),decode(repeat('0d',32),'hex'),1,'2026-12-16 00:00:00+00'::timestamptz FROM generate_series(1, 1941) g;
         INSERT INTO checklist.manifest_contributors (project_id,manifest_id,ordinal,snapshot)
         SELECT 'p'||(1+(g%20)),'mf-'||(1+(g%1941)),g%5,'{}'::jsonb FROM generate_series(1, 4917) g ON CONFLICT DO NOTHING;
         INSERT INTO checklist.uploads (id,object_id,principal,grant_generation,staging_key,expires_at,state,revision)
         SELECT ('00000000-0000-4000-3000-'||lpad(to_hex(g),12,'0'))::uuid,('00000000-0000-4000-8000-'||lpad(to_hex(1+(g%30000)),12,'0'))::uuid,
                'u'||(g%40),1,'stage/'||g,'2026-12-16 00:00:00+00'::timestamptz+interval '1 hour','published',1 FROM generate_series(1, 1872) g;
         INSERT INTO checklist.triage_memberships (project_id,id,revision,triage_id,task_id,joined_at)
         SELECT 'p'||(1+(g%20)),'tm-'||g,1,'tr-'||(1+(g%200)),'t'||(1+(g%2421)),'2026-12-16 00:00:00+00'::timestamptz FROM generate_series(1, 1955) g;
         INSERT INTO checklist.review_requests (project_id,id,revision,task_id,manifest_id,gate,state,created_at)
         SELECT 'p'||(1+(g%20)),'rr-'||g,1,'t'||(1+(g%2421)),'mf-'||(1+(g%1941)),'review','closed','2026-12-16 00:00:00+00'::timestamptz FROM generate_series(1, 1941) g;
         INSERT INTO checklist.reviews (project_id,id,revision,task_id,review_request_id,manifest_id,actor,gate,verdict,created_at)
         SELECT 'p'||(1+(g%20)),'rv-'||g,1,'t'||(1+(g%2421)),'rr-'||(1+(g%1941)),'mf-'||(1+(g%1941)),'s'||(1+(g%100)),'review','pass','2026-12-16 00:00:00+00'::timestamptz FROM generate_series(1, 1921) g;
         INSERT INTO checklist.findings (project_id,id,revision,task_id,gate,severity,state,created_at)
         SELECT 'p'||(1+(g%20)),'fd-'||g,1,'t'||(1+(g%2421)),'review','low','closed','2026-12-16 00:00:00+00'::timestamptz FROM generate_series(1, 1666) g;
         INSERT INTO checklist.identity_token_families (id,issuer_id,incarnation,authority_epoch)
         SELECT ('00000000-0000-4000-6000-'||lpad(to_hex(g),12,'0'))::uuid,'s'||(1+(g%3937)),'00000000-0000-4000-a000-000000000001'::uuid,1 FROM generate_series(1, 1232) g;
         INSERT INTO checklist.reservations (project_id,attempt_id,ordinal,scope_kind,permission,lane_id,units)
         SELECT 'p'||(1+(g%20)),'at-'||(1+(g%4994)),g%5,'lane','reserve','lane_'||(g%10),1 FROM generate_series(1, 6274) g ON CONFLICT DO NOTHING;
         INSERT INTO checklist.media_terminal_grant_changes (project_id,issuer_id,revision)
         SELECT 'p'||(1+(g%20)),'s'||(1+(g%3937)),1 FROM generate_series(1, 5475) g ON CONFLICT DO NOTHING;
         INSERT INTO checklist.agents_ticket_recipients (project_id,task_id,recipient,copies)
         SELECT 'p'||(1+(g%20)),'t'||(1+(g%2421)),'s'||(1+(g%3937)),1 FROM generate_series(1, 2090) g ON CONFLICT DO NOTHING;
         INSERT INTO checklist.move_import_parts (path,digest,bytes,row_count)
         SELECT 'records/p-'||g||'.ndjson',decode(repeat('0e',32),'hex'),1024,10 FROM generate_series(1, 5953) g",
    ),
];
