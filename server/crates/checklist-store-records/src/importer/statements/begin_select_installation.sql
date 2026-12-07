SELECT admission_mode, current_setting('fsync')='on' AND current_setting('full_page_writes')='on'
FROM checklist.installation WHERE server_id=$1 AND incarnation=$2
AND NOT pg_is_in_recovery() AND current_setting('server_encoding')='UTF8' FOR UPDATE
