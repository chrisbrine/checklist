//! CL-798: an event's identity (id, seq, occurred_at) is immutable (070253). A change that
//! would move the row to another monthly partition runs as a row DELETE there, which the
//! set-based `epic_ref_gone` statement trigger (070251) does not see, so it must refuse; so
//! must every other UPDATE that names one of the columns, even with an unchanged value. Other
//! updates (here a payload edit) and deletes keep every layout exact.
use crate::fixture::SEED;
use crate::oracle::{assert_layouts_match, assert_rejected, exec, open};

/// Two monthly partitions, an event in December that names an Epic, and a reserved January
/// identity, so the cross-partition move below satisfies the event_ids foreign key.
const MONTHS: &str = r#"
CREATE TABLE checklist.events_2026_12 PARTITION OF checklist.events
    FOR VALUES FROM ('2026-12-01 00:00:00+00') TO ('2027-01-01 00:00:00+00');
CREATE TABLE checklist.events_2027_01 PARTITION OF checklist.events
    FOR VALUES FROM ('2027-01-01 00:00:00+00') TO ('2027-02-01 00:00:00+00');
INSERT INTO checklist.event_ids (id, seq, occurred_at)
VALUES ('ev-dec', 1, '2026-12-19T00:00:01Z'), ('ev-jan', 2, '2027-01-02T00:00:00Z');
INSERT INTO checklist.events (seq, occurred_at, id, project_id, entity_id, actor, kind, visibility, payload)
VALUES (1, '2026-12-19T00:00:01Z', 'ev-dec', 'proj-a', 'e-1', 'owner', 'group_edited', 'project',
        '{"epic_id":"e-1","names":"PB-E1"}');"#;

/// The cross-partition move first; the others stay in December or name an unchanged column.
const REFUSED: [&str; 5] = [
    "UPDATE checklist.events SET id = 'ev-jan', seq = 2, occurred_at = '2027-01-02T00:00:00Z'
     WHERE id = 'ev-dec'",
    "UPDATE checklist.events SET occurred_at = occurred_at + interval '1 second' WHERE id = 'ev-dec'",
    "UPDATE checklist.events SET seq = 3 WHERE id = 'ev-dec'",
    "UPDATE checklist.events SET id = 'ev-renamed' WHERE id = 'ev-dec'",
    "UPDATE checklist.events SET seq = seq, payload = '{}' WHERE id = 'ev-dec'",
];

/// An update that names no identity column; it re-indexes the event's tokens.
const KEEPS: &str = "UPDATE checklist.events
    SET payload = '{\"epic_id\":\"e-1\",\"x\":\"PA-1\"}' WHERE id = 'ev-dec'";

pub(crate) async fn event_identity_is_immutable() {
    let pool = open().await;
    exec(&pool, SEED).await;
    exec(&pool, MONTHS).await;
    let seeded = assert_layouts_match(&pool, "identity-seed").await;
    for sql in REFUSED {
        assert_rejected(&pool, sql, "23514").await;
    }
    assert_layouts_match(&pool, "identity-refused").await;
    exec(&pool, KEEPS).await;
    assert_layouts_match(&pool, "identity-kept").await;
    exec(&pool, "DELETE FROM checklist.events WHERE id = 'ev-dec'").await;
    let deleted = assert_layouts_match(&pool, "identity-deleted").await;
    assert_eq!(
        seeded.sources,
        deleted.sources + 1,
        "{seeded:?} {deleted:?}"
    );
}
