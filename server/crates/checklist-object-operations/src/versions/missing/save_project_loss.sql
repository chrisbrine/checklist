INSERT INTO checklist.internal_receipts
(id,project_id,family,revision,subject_id,state,created_at,details)
VALUES($1,$2,'managed_file_loss',1,$3,'settled',clock_timestamp(),$4)
