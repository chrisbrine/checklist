, search AS (SELECT casefold($3::text COLLATE "pg_unicode_fast") AS term), matching AS (
    SELECT r.project,r.id,r.row,r.revisions,
        row_number() OVER (ORDER BY r.project COLLATE "C",r.id COLLATE "C") AS ordinal
    FROM requests r JOIN checklist.human_requests h ON (h.project_id,h.id)=(r.project,r.id)
    CROSS JOIN search s
    WHERE r.row->>'status'=$2 AND ($4::text IS NULL OR r.project=$4)
      AND (strpos(casefold(concat_ws(' ',r.row->>'title',h.form->>'title',h.form->>'explanation',
            h.details->>'explanation',h.form->>'questions',h.form->>'file_requests') COLLATE "pg_unicode_fast"),s.term)>0
        OR EXISTS (SELECT FROM checklist.messages m
            LEFT JOIN checklist.conversations c ON (c.project_id,c.id)=(m.project_id,m.conversation_id)
            WHERE m.project_id=h.project_id AND m.task_id IS NOT DISTINCT FROM h.task_id
              AND m.triage_id IS NULL AND m.epic_id IS NULL
              AND (m.details->>'human_request_id') COLLATE "C"=h.id
              AND (m.conversation_id IS NULL OR c.owner_participant)
              AND strpos(casefold(m.body COLLATE "pg_unicode_fast"),s.term)>0)
        OR EXISTS (SELECT FROM checklist.request_responses a
            WHERE (a.project_id,a.request_id)=(h.project_id,h.id)
              AND strpos(casefold(concat_ws(' ',a.payload->>'explanation',a.payload->>'answer',
                  a.payload->>'answers') COLLATE "pg_unicode_fast"),s.term)>0))
)
SELECT count(*) AS total,
    encode(checklist.owner_inbox_digest(
        sha256(convert_to(jsonb_build_array(project,id,row,revisions)::text,'UTF8')) ORDER BY ordinal),'hex') AS basis,
    coalesce(jsonb_agg(row ORDER BY ordinal) FILTER(WHERE ordinal>$5 AND ordinal<=$5+$6),'[]'::jsonb) AS rows
FROM matching
