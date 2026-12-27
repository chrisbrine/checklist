-- Lightweight epoch and timestamp read for non-cacheable paged record projections.
SELECT i.event_window_epoch,
       extract(epoch FROM transaction_timestamp())::bigint
FROM checklist.installation i
WHERE i.singleton
