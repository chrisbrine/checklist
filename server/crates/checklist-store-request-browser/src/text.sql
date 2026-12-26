), filtered AS MATERIALIZED (
 SELECT v.row,v.created_at,v.project_id,v.id FROM visible v
 WHERE $2='' OR strpos(casefold(concat_ws(' ',
    v.row->>'title',v.row->>'task_key',v.ticket_title,v.row->>'requester',v.form->>'explanation',
    v.form#>>'{command,text}',v.form#>>'{command,expected_result}',
    (SELECT string_agg(value,' ') FROM jsonb_array_elements_text(
      jsonb_path_query_array(v.form,'$.questions[*].prompt') ||
      jsonb_path_query_array(v.form,'$.questions[*].options[*].label') ||
      jsonb_path_query_array(v.form,'$.questions[*].command.text') ||
      jsonb_path_query_array(v.form,'$.questions[*].command.expected_result') ||
      jsonb_path_query_array(v.form,'$.file_requests[*].prompt'))),
    (SELECT string_agg(concat_ws(' ',a.payload->>'explanation',
       (SELECT string_agg(value,' ') FROM jsonb_array_elements_text(
        jsonb_path_query_array(a.payload,'$.answers[*].text') ||
        jsonb_path_query_array(a.payload,'$.answers[*].custom_text') ||
        jsonb_path_query_array(a.payload,'$.files[*].explanation'))),
       (SELECT string_agg(opt->>'label',' ') FROM jsonb_array_elements(
         CASE WHEN jsonb_typeof(a.payload->'answers')='array' THEN a.payload->'answers' ELSE '[]' END) ans
        JOIN jsonb_array_elements(CASE WHEN a.form_revision=v.form_revision THEN
             CASE WHEN a.payload->>'form_identity'=v.details->>'form_identity' AND jsonb_typeof(v.form->'questions')='array' THEN v.form->'questions' END
           ELSE (SELECT h->'questions' FROM jsonb_array_elements(
               CASE WHEN jsonb_typeof(v.details->'form_history')='array' THEN v.details->'form_history' ELSE '[]' END) h
             WHERE h->>'form_revision'=a.form_revision::text
               AND h->>'form_identity'=a.payload->>'form_identity' AND jsonb_typeof(h->'questions')='array' LIMIT 1) END) q
          ON q->>'id'=ans->>'question_id'
        CROSS JOIN LATERAL jsonb_array_elements(
           CASE WHEN jsonb_typeof(q->'options')='array' THEN q->'options' ELSE '[]' END) opt
        WHERE ans->'option_ids' ? (opt->>'id'))),' ')
     FROM checklist.request_responses a WHERE (a.project_id,a.request_id)=(v.project_id,v.id)
          AND a.origin IN ('owner_verified','legacy_human')),
    CASE WHEN v.notes THEN (SELECT string_agg(m.body,' ') FROM checklist.messages m
      LEFT JOIN checklist.conversations c ON (c.project_id,c.id)=(m.project_id,m.conversation_id)
      WHERE m.project_id=v.project_id AND m.task_id IS NOT DISTINCT FROM v.task_id
        AND m.triage_id IS NULL AND m.epic_id IS NULL AND m.details->>'human_request_id'=v.id AND
