SELECT revision::bigint FROM checklist.objects WHERE id=$1
AND state IN ('available','missing') FOR UPDATE
