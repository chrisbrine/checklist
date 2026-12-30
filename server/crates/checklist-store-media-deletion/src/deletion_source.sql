-- A record holds its own ID among its tokens. The token that hashes to the source is that ID.
SELECT kinds.record_type,token.target
FROM checklist.epic_refs_from('record',$2,$1) token
CROSS JOIN (VALUES
    ('attachments','attachment'),('attempts','attempt'),('batches','batch'),
    ('conversations','conversation'),('deliveries','delivery'),
    ('direction_dispositions','direction_disposition'),('epics','epic'),('findings','finding'),
    ('handoffs','handoff'),('human_requests','owner_request'),('import_records','import_record'),
    ('manifests','manifest'),('media_records','media_record'),('messages','message'),
    ('objects','object'),('relations','relation'),('request_responses','request_response'),
    ('review_requests','review_request'),('reviews','review'),('storage_holds','storage_hold'),
    ('tickets','ticket'),('triages','triage'),('workflow_records','workflow_record')
) kinds(source_table,record_type)
WHERE checklist.epic_reference_source_id(kinds.source_table,'record',
    jsonb_build_object('id',token.target))=$2
LIMIT 1
