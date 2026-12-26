(target_attachment_id IS NOT NULL OR target_manifest_id IS NOT NULL OR details ? 'review_request_id'
                 OR form->>'target_attachment_id' IS NOT NULL OR form->>'target_manifest_id' IS NOT NULL
                 OR form->>'review_request_id' IS NOT NULL)
