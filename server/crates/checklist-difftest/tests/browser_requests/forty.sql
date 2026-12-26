-- Forty distinct large revisions in the first fifty responses force both byte cuts.
UPDATE checklist.human_requests SET details=jsonb_set(details,'{form_history}',(
 SELECT jsonb_agg(h||jsonb_build_object('replaced_at',1700000000+n)||
    CASE WHEN n BETWEEN 2 AND 41 THEN jsonb_build_object('form_identity',lpad(n::text,64,'0'),
      'questions',jsonb_build_array(jsonb_build_object(
        'type','choice','id','q','multiple',true,'prompt','Form '||n,
        'options',(SELECT jsonb_agg(jsonb_build_object(
          'id','choice'||k,'label',rpad(n||'-'||k||'-',1000,'y')) ORDER BY k)
          FROM generate_series(0,99) k)))) ELSE '{}' END ORDER BY n)
 FROM jsonb_array_elements(details->'form_history') WITH ORDINALITY x(h,n))) WHERE id='r';

UPDATE checklist.request_responses a SET form_revision=x.rev,
    payload=jsonb_set(a.payload,'{form_identity}',to_jsonb(lpad(x.rev::text,64,'0')))
 FROM (SELECT 'a'||i AS id,2+(i-1)%40 AS rev FROM generate_series(1,50) i) x
 WHERE a.id=x.id AND a.request_id='r';
UPDATE checklist.messages m SET details=jsonb_set(m.details,'{form_revision}',to_jsonb(a.form_revision))
 FROM checklist.request_responses a WHERE a.id=m.details->>'human_response_id' AND a.request_id='r';
ANALYZE checklist.human_requests;
ANALYZE checklist.request_responses;
