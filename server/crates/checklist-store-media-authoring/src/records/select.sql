SELECT jsonb_build_object(
    'id',id,'project_id',project_id,'revision',revision,'type_id',type_id,
    'round_id',round_id,'item_id',item_id,'task_id',task_id,'state',state
), details, payload_id FROM checklist.media_records
