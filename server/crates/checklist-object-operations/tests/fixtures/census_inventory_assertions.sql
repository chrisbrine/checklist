CREATE TEMP TABLE sources(source text);
INSERT INTO sources SELECT unnest(ARRAY['originals','attachment','project','project_icon','source_execution',
  'attachment_import','storage_job','source_capture','manifest','expected_icon','expected_import','expected_workflow']);
CREATE TEMP VIEW seek_rows AS SELECT s.source,c.*
FROM sources s CROSS JOIN LATERAL pg_temp.census(
 'source-smoke',s.source,'','00000000-0000-0000-0000-000000000000','',48,false) c;
CREATE TEMP VIEW prior_inventory AS SELECT p-'settled_loss' AS item
FROM pg_temp.prior('source-smoke',NULL,NULL,NULL,NULL) p;
CREATE TEMP VIEW seek_inventory AS
SELECT requirement-'settled_loss' AS item FROM seek_rows WHERE requirement IS NOT NULL;
DO $probe$
BEGIN
  IF EXISTS ((SELECT * FROM seek_inventory EXCEPT ALL SELECT * FROM prior_inventory)
       UNION ALL (SELECT * FROM prior_inventory EXCEPT ALL SELECT * FROM seek_inventory)) THEN
    RAISE EXCEPTION 'census inventory differs from exact settlement inventory';
  END IF;
  IF NOT EXISTS (SELECT 1 FROM seek_rows WHERE id='a-filtered' AND requirement IS NULL)
     OR NOT EXISTS (SELECT 1 FROM seek_rows WHERE id='a-noncurrent-object' AND requirement IS NULL)
     OR NOT EXISTS (SELECT 1 FROM seek_rows WHERE representation='archived-preview' AND NOT active AND requirement IS NULL) THEN
    RAISE EXCEPTION 'non-requirement candidates failed to advance the seek';
  END IF;
  IF (SELECT count(*) FROM seek_inventory)<>13 THEN
    RAISE EXCEPTION 'expected thirteen inspectable or incomplete requirements, found %', (SELECT count(*) FROM seek_inventory);
  END IF;
  IF NOT EXISTS (SELECT 1 FROM seek_rows WHERE source='originals' AND id='a-retained-loss'
      AND requirement->>'object_id' IS NULL AND requirement->>'original_loss' IS NOT NULL)
     OR NOT EXISTS (SELECT 1 FROM seek_rows WHERE source='originals' AND id='a-ambiguous'
      AND requirement->>'object_id' IS NULL AND requirement->>'original_loss' IS NULL) THEN
    RAISE EXCEPTION 'retained loss must distinguish absent and ambiguous original references';
  END IF;
  IF (SELECT count(*) FROM pg_temp.census(
      'source-smoke','manifest','manifest-fixture','00000000-0000-0000-0000-000000000005',
      'capture-via-manifest:first',1,true) WHERE representation='capture-via-manifest:second')<>1 THEN
    RAISE EXCEPTION 'same object and reference did not resume by representation';
  END IF;
END
$probe$;
SELECT 'mixed inventory parity, filtered candidates, and same-object seek passed';
-- Projected direct and manifest references can have different immutable keys
-- for the same imported file. Only their common capture ID and entry identify it.
INSERT INTO checklist.objects
 (id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,object_key,
  display_name,size,sha256,state,created_at,updated_at)
SELECT ('00000000-0000-0000-0000-'||lpad(n::text,12,'0'))::uuid,gen_random_uuid(),'source-smoke','ticket',
       'source_capture',1,1,'synthetic-managed',
       format('projects/source-smoke/tickets/ticket/source_capture/object-%s/v1/file',n),
       'file',1,decode(repeat(sha,32),'hex'),'missing',statement_timestamp(),statement_timestamp()
FROM (VALUES (10,'ab'),(11,'ab'),(12,'cd'),(13,'ab'),(14,'ab')) obj(n,sha);
INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details)
VALUES ('capture-shared','source-smoke','ticket','source_capture',1,'complete','{"files":[]}'),
       ('capture-conflict','source-smoke','ticket','source_capture',1,'complete','{"files":[]}'),
       ('00000000-0000-0000-0000-000000000013','source-smoke','ticket','source_capture',1,'complete',
        '{"archive_object_id":"00000000-0000-0000-0000-000000000013"}'),
       ('00000000-0000-0000-0000-000000000014','source-smoke','ticket','source_capture',1,'complete',
        '{"archive_object_id":"00000000-0000-0000-0000-000000000014","archive_attachment_id":"native-archive"}');
INSERT INTO checklist.manifests(project_id,id,task_id,revision,digest,acceptance_revision,created_at)
SELECT 'source-smoke',id,'ticket',revision,decode(repeat('ab',32),'hex'),1,statement_timestamp()
FROM (VALUES ('nested-first',1),('nested-last',2)) m(id,revision);
INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size)
VALUES ('source-smoke','native-archive',1,'ticket','Native archive','managed','available',decode(repeat('ab',32),'hex'),1);
INSERT INTO checklist.object_references(object_id,project_id,ticket_id,ref_kind,ref_id,representation,active)
SELECT ('00000000-0000-0000-0000-'||lpad(n::text,12,'0'))::uuid,'source-smoke','ticket',kind,id,rep,true
FROM (VALUES
 (10,'source_capture','capture-shared','capture-shared:first'),
 (10,'source_capture','capture-shared','capture-shared:first-alias'),
 (10,'manifest','nested-first','capture-shared:first'),
 (10,'manifest','nested-first','capture-shared:second'),
 (1,'manifest','nested-first','not-a-capture:original'),
 (5,'manifest','nested-first','original'),
 (11,'manifest','nested-last','capture-shared:first'),
 (5,'manifest','nested-first','capture-shared:second'),
 (5,'manifest','nested-last','capture-shared:second'),
 (10,'source_capture','capture-conflict','capture-conflict:entry'),
 (12,'manifest','nested-last','capture-conflict:entry'),
 (13,'manifest','nested-first','00000000-0000-0000-0000-000000000013:archive'),
 (14,'manifest','nested-first','00000000-0000-0000-0000-000000000014:archive'),
 (14,'source_capture','00000000-0000-0000-0000-000000000014','archive'),
 (14,'attachment','native-archive','original')
) refs(n,kind,id,rep);


INSERT INTO checklist.internal_receipts(id,project_id,family,revision,subject_id,state,created_at,details)
VALUES ('prior-manifest-loss','source-smoke','managed_file_loss',1,'capture-shared','settled',statement_timestamp(),
        '{"family":"source_capture","authority_record_id":"nested-first","object_id":"00000000-0000-0000-0000-000000000010",
          "loss":{"state":"settled","authority_record_id":"nested-first"}}'),
       ('unrelated-object-loss','source-smoke','managed_file_loss',1,'capture-conflict','settled',statement_timestamp(),
        '{"family":"source_capture","authority_record_id":"nested-last","object_id":"00000000-0000-0000-0000-000000000012",
          "loss":{"state":"settled","authority_record_id":"nested-last"}}');

-- Sweep every physical source independently at issue limits whose raw SQL
-- batches may cross the underlying 48-position cap.
CREATE FUNCTION pg_temp.alias_pages(batch_size int)
RETURNS SETOF jsonb LANGUAGE plpgsql AS $fn$
DECLARE source_kind text; previous record; current_row record; positions int;
BEGIN
  FOR source_kind IN SELECT source FROM sources LOOP
    SELECT ''::text AS id,false AS active,'00000000-0000-0000-0000-000000000000'::uuid AS object,
           ''::text AS representation INTO previous;
    LOOP
      positions := 0;
      FOR current_row IN SELECT * FROM pg_temp.census(
          'source-smoke',source_kind,previous.id,COALESCE(previous.object,'00000000-0000-0000-0000-000000000000'),
          COALESCE(previous.representation,''),least(batch_size,48),previous.active)
      LOOP
        positions := positions+1;
        SELECT current_row.id,current_row.active,current_row.object,current_row.representation INTO previous;
        IF current_row.requirement->>'record_id' IN ('capture-shared','capture-conflict','native-archive',
              '00000000-0000-0000-0000-000000000013','00000000-0000-0000-0000-000000000014') THEN
          RETURN NEXT current_row.requirement;
        END IF;
      END LOOP;
      EXIT WHEN positions<least(batch_size,48);
    END LOOP;
  END LOOP;
END
$fn$;
DO $probe$
DECLARE page_limit int; total int;
BEGIN
  FOREACH page_limit IN ARRAY ARRAY[1,2,48,200] LOOP
    CREATE TEMP TABLE capture_alias_results AS SELECT item FROM pg_temp.alias_pages(page_limit) AS f(item);
    SELECT count(*) INTO total FROM capture_alias_results;
    IF total<>5 OR EXISTS (
        (SELECT item->>'family',item->>'record_id',item->>'authority_record_id',
                item->>'relative_path' IS NULL FROM capture_alias_results
         EXCEPT ALL VALUES
           ('source_capture','capture-shared',NULL,false),
           ('source_capture','capture-shared','nested-first',false),
           ('source_capture','capture-conflict',NULL,true),
           ('source_capture','00000000-0000-0000-0000-000000000013',NULL,false),
           ('attachment_original','native-archive',NULL,false))
    ) THEN
      RAISE EXCEPTION 'incorrect capture identity or authority at batch size %, count %',page_limit,total;
    END IF;
    DROP TABLE capture_alias_results;
  END LOOP;
  IF (SELECT count(*) FROM pg_temp.prior('source-smoke','source_capture','capture-shared',
      'projects/source-smoke/tickets/ticket/source_capture/object-10/v1/file',NULL) AS p(value)
      WHERE value->'settled_loss'->>'authority_record_id'='nested-first')<>1 THEN
    RAISE EXCEPTION 'the direct census authority must recover the exact prior settlement';
  END IF;
  IF EXISTS (SELECT 1 FROM pg_temp.prior('source-smoke','source_capture','capture-shared',
       'projects/source-smoke/tickets/ticket/source_capture/object-11/v1/file','nested-last'))
     OR EXISTS (SELECT 1 FROM pg_temp.prior('source-smoke','source_capture','capture-conflict',
       'projects/source-smoke/tickets/ticket/source_capture/object-10/v1/file',NULL))
     OR EXISTS (SELECT 1 FROM pg_temp.prior('source-smoke','source_capture','00000000-0000-0000-0000-000000000014',
       'projects/source-smoke/tickets/ticket/source_capture/object-14/v1/file',NULL)) THEN
    RAISE EXCEPTION 'an alias, conflicting descriptor or attachment-owned object became settleable';
  END IF;
  IF (SELECT count(*) FROM pg_temp.prior('source-smoke','source_capture','capture-shared',
       'projects/source-smoke/tickets/ticket/source_capture/00000000-0000-0000-0000-000000000005/v1/file',
       'nested-first'))<>1
     OR EXISTS (SELECT 1 FROM pg_temp.prior('source-smoke','source_capture','nested-first',
       'projects/source-smoke/tickets/ticket/source_capture/00000000-0000-0000-0000-000000000005/v1/file',
       'nested-first')) THEN
    RAISE EXCEPTION 'selection must distinguish the capture ID and manifest authority ID';
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_temp.alias_pages(48) f(item) WHERE item->>'record_id'='capture-shared'
      AND item->>'object_id'='00000000-0000-0000-0000-000000000010'
      AND item->'settled_loss'='true'::jsonb)
     OR EXISTS (SELECT 1 FROM pg_temp.alias_pages(48) f(item) WHERE item->>'record_id'='capture-conflict'
      AND item->'settled_loss'='true'::jsonb) THEN
    RAISE EXCEPTION 'capture receipts must match the same immutable object and capture ID';
  END IF;
END
$probe$;
SELECT 'capture aliases, conflicts, native archives, distinct files and settlement authority passed';

INSERT INTO checklist.object_references(object_id,project_id,ticket_id,ref_kind,ref_id,representation,active)
SELECT '00000000-0000-0000-0000-000000000005','source-smoke','ticket','manifest','manifest-fixture',
       'sample-'||lpad(n::text,5,'0'),true
FROM generate_series(1,10000) n;
ANALYZE checklist.object_references;
DO $probe$
DECLARE
  page_count bigint;
  first_rep text;
BEGIN
  SELECT count(*),min(representation) INTO page_count,first_rep
  FROM pg_temp.census('source-smoke','manifest','manifest-fixture',
       '00000000-0000-0000-0000-000000000005','sample-09700',48,true);
  IF page_count<>48 OR first_rep<>'sample-09701' THEN
    RAISE EXCEPTION 'deep reference seek returned % rows from %',page_count,first_rep;
  END IF;
END
$probe$;
SELECT '48-row seek through 10,000 representations passed';

INSERT INTO checklist.object_references(object_id,project_id,ticket_id,ref_kind,ref_id,representation,active)
SELECT '00000000-0000-0000-0000-000000000005','source-smoke','ticket','manifest','manifest-fixture',
       'inactive-'||lpad(n::text,5,'0'),false
FROM generate_series(1,10000) n;
DO $probe$
BEGIN
  IF (SELECT count(*) FROM pg_temp.census('source-smoke','manifest','manifest-fixture',
       '00000000-0000-0000-0000-000000000005','inactive-09700',48,true)
      WHERE representation LIKE 'inactive-%' AND requirement IS NULL)<>48 THEN
    RAISE EXCEPTION 'seek skipped physical rows outside its activity group';
  END IF;
END
$probe$;
SELECT '48 opposite-activity representations consumed before eligibility';

INSERT INTO checklist.manifests(project_id,id,task_id,revision,digest,acceptance_revision,created_at)
SELECT 'source-smoke','lookaside-'||lpad(n::text,3,'0'),'ticket',1,decode(repeat('ab',32),'hex'),1,
       TIMESTAMPTZ '2026-01-01' + n*INTERVAL '1 second'
FROM generate_series(1,20) n;
INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details)
VALUES ('capture-beyond-probe','source-smoke','ticket','source_capture',1,'complete','{"files":[]}');
INSERT INTO checklist.object_references(object_id,project_id,ticket_id,ref_kind,ref_id,representation,active)
VALUES ('00000000-0000-0000-0000-000000000005','source-smoke','ticket','manifest','lookaside-020',
        'capture-beyond-probe:original',true);
DO $probe$
BEGIN
  IF EXISTS (
      SELECT 1 FROM pg_temp.census('source-smoke','expected_workflow','',gen_random_uuid(),'',48,false)
      WHERE id='capture-beyond-probe' AND requirement IS NOT NULL
  ) OR NOT EXISTS (
      SELECT 1 FROM pg_temp.census('source-smoke','manifest','lookaside-020',
           '00000000-0000-0000-0000-000000000005','',48,true)
      WHERE requirement->>'record_id'='capture-beyond-probe' AND requirement->>'state'='available'
  ) THEN
    RAISE EXCEPTION 'expected capture duplicated the exact link beyond the old bounded probe';
  END IF;
END
$probe$;
SELECT 'expected capture defers to its exact embedded link beyond the old probe';

INSERT INTO checklist.object_references(object_id,project_id,ticket_id,ref_kind,ref_id,representation,active)
SELECT '00000000-0000-0000-0000-000000000005','source-smoke','ticket','manifest','manifest-fixture',
       'capture-inactive:'||lpad(n::text,5,'0'),false
FROM generate_series(1,10000) n;
INSERT INTO checklist.object_references(object_id,project_id,ticket_id,ref_kind,ref_id,representation,active)
VALUES ('00000000-0000-0000-0000-000000000005','source-smoke','ticket','manifest','manifest-fixture',
        'capture-inactive:99999',true);
DO $probe$
BEGIN
  IF NOT EXISTS (
      SELECT 1 FROM pg_temp.census('source-smoke','manifest','manifest-fixture',
           '00000000-0000-0000-0000-000000000005','capture-inactive:09999',4,true)
      WHERE representation='capture-inactive:99999'
        AND requirement->>'record_id'='capture-inactive' AND requirement->>'state'='available'
  ) THEN
    RAISE EXCEPTION 'bounded duplicate probe suppressed the only eligible manifest link';
  END IF;
END
$probe$;
SELECT 'active link after 10,000 inactive colon-prefixed duplicates passed';

INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,details)
VALUES ('capture-direct','source-smoke','ticket','source_capture',1,'complete','{}');
INSERT INTO checklist.object_references(object_id,project_id,ticket_id,ref_kind,ref_id,representation,active)
SELECT '00000000-0000-0000-0000-000000000005','source-smoke','ticket','source_capture','capture-direct',
       'capture-direct:'||lpad(n::text,5,'0'),false
FROM generate_series(1,10000) n;
INSERT INTO checklist.object_references(object_id,project_id,ticket_id,ref_kind,ref_id,representation,active)
VALUES ('00000000-0000-0000-0000-000000000005','source-smoke','ticket','source_capture','capture-direct',
        'capture-direct:99999',true);
DO $probe$
BEGIN
  IF NOT EXISTS (
      SELECT 1 FROM pg_temp.census('source-smoke','source_capture','capture-direct',
           '00000000-0000-0000-0000-000000000005','capture-direct:09999',4,true)
      WHERE representation='capture-direct:99999'
        AND requirement->>'record_id'='capture-direct' AND requirement->>'state'='available'
  ) THEN
    RAISE EXCEPTION 'bounded duplicate probe suppressed the only eligible direct source link';
  END IF;
END
$probe$;
SELECT 'direct source link after 10,000 inactive duplicates passed';

INSERT INTO checklist.object_references(object_id,project_id,ticket_id,ref_kind,ref_id,representation,active)
SELECT '00000000-0000-0000-0000-000000000005','source-smoke','ticket','manifest','manifest-fixture',
       'deep-capture:'||lpad(n::text,5,'0'),true
FROM generate_series(1,10000) n;
ANALYZE checklist.object_references;
DO $probe$
BEGIN
  IF (SELECT count(*) FROM pg_temp.census('source-smoke','manifest','manifest-fixture',
       '00000000-0000-0000-0000-000000000005','deep-capture:',1,true)
      WHERE requirement->>'record_id'='deep-capture')<>1
     OR (SELECT count(*) FROM pg_temp.census('source-smoke','manifest','manifest-fixture',
       '00000000-0000-0000-0000-000000000005','deep-capture:09700',48,true)
      WHERE representation LIKE 'deep-capture:%' AND requirement IS NULL)<>48 THEN
    RAISE EXCEPTION 'an exact embedded object repeated across physical windows';
  END IF;
END
$probe$;
SELECT 'one embedded authority across 10,000 active aliases passed';
