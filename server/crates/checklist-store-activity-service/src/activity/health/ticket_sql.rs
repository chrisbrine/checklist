//! The work-health ticket read, with its write lock expanded once (CL-684).
use std::sync::OnceLock;

static TICKET_READ_SQL: &str = "SELECT t.revision::bigint, s.category,
           COALESCE((t.details->>'acceptance_revision')::bigint,1) AS acceptance,
           t.current_manifest_id::text AS manifest,
           floor(EXTRACT(EPOCH FROM t.created_at))::bigint AS created,
           t.details->'work_health' AS health,p.details->'work_health_settings' AS settings,
           p.details->>'work_health_generation' AS settings_generation,
           floor(EXTRACT(EPOCH FROM (p.details->>'work_health_changed_at')::timestamptz))::bigint
                AS settings_changed_at
        FROM checklist.tickets t
        JOIN checklist.projects p ON p.id=t.project_id AND NOT p.archived
        JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
        WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged AND NOT t.trashed AND NOT t.archived";

static TICKET_WRITE_SQL: OnceLock<String> = OnceLock::new();
static TICKET_NOWAIT_SQL: OnceLock<String> = OnceLock::new();

/// The plain read is a static literal; the locking form is built on first use.
pub(super) fn ticket_sql(write: bool) -> &'static str {
    if write {
        TICKET_WRITE_SQL.get_or_init(|| format!("{TICKET_READ_SQL} FOR UPDATE OF t FOR SHARE OF p"))
    } else {
        TICKET_READ_SQL
    }
}

/// Non-blocking write lock form used by the background health loop.
pub(super) fn ticket_nowait_sql() -> &'static str {
    TICKET_NOWAIT_SQL
        .get_or_init(|| format!("{TICKET_READ_SQL} FOR UPDATE OF t NOWAIT FOR SHARE OF p NOWAIT"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_write_sql_is_built_once_from_the_read_sql() {
        let locked = ticket_sql(true);
        assert!(std::ptr::eq(locked, ticket_sql(true)));
        assert_eq!(
            locked,
            format!("{TICKET_READ_SQL} FOR UPDATE OF t FOR SHARE OF p")
        );
        assert!(!locked.contains("{TICKET_READ_SQL}"));
        assert!(std::ptr::eq(ticket_sql(false), TICKET_READ_SQL));
        let nowait = ticket_nowait_sql();
        assert!(std::ptr::eq(nowait, ticket_nowait_sql()));
        assert_eq!(
            nowait,
            format!("{TICKET_READ_SQL} FOR UPDATE OF t NOWAIT FOR SHARE OF p NOWAIT")
        );
    }
}
