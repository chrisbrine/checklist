-- CL-825: what the Media review page draws for the takes of one page besides their files: which files are
-- references and their place in the layout, the round's title, the number of candidates, the item's frame rate
-- and the current suggestion.
-- $1 holds the media rows of that page whose media the reader may read. Every record is found by its own key.
WITH shown AS MATERIALIZED (
    SELECT r.place,r.project_id,r.round_id,r.id AS item_id,r.target_id
    FROM jsonb_to_recordset($1) AS r(place integer,project_id text,round_id text,id text,target_id text)
), rounds AS MATERIALIZED (
    SELECT r.project_id,r.id,type.schema->'layout' AS layout,left(round.body->>'title',512) AS title,
        jsonb_path_query_array(round.body,'$.dismissed_suggestions.*.target_id') AS dismissed,
        -- The order of the Mac card: the slots of the layout's list, then the older single slot.
        (SELECT jsonb_object_agg(o.slot,jsonb_build_object('place',o.place,'label',left(COALESCE((
                SELECT NULLIF(named->>'label','') FROM jsonb_path_query(type.schema,'$.slots[*]') named
                WHERE named->>'id'=o.slot LIMIT 1),
                upper(left(o.slot,1))||replace(substr(o.slot,2),'_',' ')),120)))
            FROM (SELECT slot#>>'{}' AS slot,min(place) AS place FROM jsonb_path_query(
                jsonb_path_query_array(type.schema,'$.layout.reference_slot_ids[*]')
                || jsonb_path_query_array(type.schema,'$.layout.reference_slot_id'),'$[*]')
                WITH ORDINALITY AS listed(slot,place) GROUP BY 1) o WHERE o.slot IS NOT NULL) AS reference_slots
    FROM (SELECT DISTINCT project_id,round_id FROM shown) s
    JOIN checklist.media_records r ON r.project_id=s.project_id AND r.id=s.round_id AND r.family='media_round'
    CROSS JOIN LATERAL (
        SELECT COALESCE(checklist.retention_receipt_payload(r.payload_id),r.details::jsonb) AS body) round
    JOIN checklist.media_records d ON d.project_id=r.project_id AND d.id=r.details->>'type_revision_id'
        AND d.family='media_review_type_revision'
    CROSS JOIN LATERAL (SELECT COALESCE(checklist.retention_receipt_payload(d.payload_id),d.details::jsonb)
        ->'schema' AS schema) type
)
SELECT s.place,jsonb_build_object('round_title',r.title,'candidates',
    jsonb_array_length(jsonb_path_query_array(target.body,'$.candidate_ids[*]')),
    'frame_rate',rate.value,'suggestion',advice.value),COALESCE(files.value,'{}')
FROM shown s JOIN rounds r ON r.project_id=s.project_id AND r.id=s.round_id
JOIN checklist.media_records t ON t.project_id=s.project_id AND t.id=s.target_id AND t.item_id=s.item_id
    AND t.family='media_item_target'
CROSS JOIN LATERAL (
    SELECT COALESCE(checklist.retention_receipt_payload(t.payload_id),t.details::jsonb) AS body) target
LEFT JOIN LATERAL (
    SELECT stated.value FROM (VALUES
        (1,target.body->'metadata'->>COALESCE(r.layout->>'frame_rate_field_id','frame_rate')),
        (2,r.layout->>'frame_rate')) raw(place,value)
    CROSS JOIN LATERAL (
        SELECT CASE WHEN raw.value ~ '^[0-9]{1,3}([.][0-9]{1,30})?$' THEN raw.value::float8 END AS value) stated
    WHERE stated.value BETWEEN 1 AND 240 ORDER BY raw.place LIMIT 1) rate ON true
LEFT JOIN LATERAL (
    SELECT jsonb_build_object('disposition',a.details->>'disposition','note',left(COALESCE(given.body->>'note',''),4000),
        'source',CASE given.body->>'source' WHEN 'check' THEN 'check' ELSE 'agent' END) AS value
    FROM checklist.media_records a CROSS JOIN LATERAL (
        SELECT COALESCE(checklist.retention_receipt_payload(a.payload_id),a.details::jsonb) AS body) given
    WHERE a.project_id=s.project_id AND a.family='media_suggestion' AND a.round_id=s.round_id AND a.item_id=s.item_id
      AND a.details->>'review_basis_signature'=t.details->>'review_basis_signature'
      AND (a.details->>'target_id'=s.target_id OR a.details->>'target_phase'='draft'
          AND a.details->>'target_id'=t.details->>'published_from_target_id')
      AND (a.details->>'disposition'='accepted' OR a.details->>'disposition' IN ('changes_requested','needs_look')
          AND NOT r.dismissed ?| ARRAY[s.target_id,t.details->>'published_from_target_id'])
    ORDER BY a.storage_order DESC LIMIT 1) advice ON true
LEFT JOIN LATERAL (
    SELECT jsonb_object_agg(f.id,f.value) AS value FROM (
        -- The order of the owner's own item read: by candidate, then as the candidate lists its files. A
        -- file in several slots stands at its first place, and its last slot says what it is. "take" says
        -- whether one of them is the slot of the take itself. It is null when the layout names no such slot. The
        -- takes of a successor belong to the item of its predecessor, and only a proven take gets into a target.
        SELECT file.id,jsonb_build_object('order',min(c.place*1000+slot.place),
            'candidate',CASE WHEN jsonb_path_exists(target.body,'$.candidate_ids[1]') THEN min(c.place) END,
            'take',bool_or(slot.body->>'slot_id'=r.layout->>'primary_slot_id'),
            'reference',r.reference_slots->((array_agg(slot.body->>'slot_id'
                ORDER BY c.place DESC,slot.place DESC))[1])) AS value
        FROM jsonb_path_query(target.body,'$.candidate_ids[*]') WITH ORDINALITY AS c(id,place)
        JOIN checklist.media_records m ON m.project_id=s.project_id AND m.id=c.id#>>'{}'
            AND m.family='media_candidate'
        CROSS JOIN LATERAL jsonb_path_query(
            COALESCE(checklist.retention_receipt_payload(m.payload_id),m.details::jsonb),'$.slots[*]')
            WITH ORDINALITY AS slot(body,place)
        CROSS JOIN LATERAL (SELECT COALESCE(slot.body->>'object_id',slot.body->>'attachment_id') AS id) file
        WHERE file.id IS NOT NULL GROUP BY file.id) f) files ON true
