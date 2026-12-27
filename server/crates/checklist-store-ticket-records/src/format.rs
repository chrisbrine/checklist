//! Shared wire formatting, validation, truncation, and byte-counting helpers (CL-921).

use checklist_domain::protocol::{
    dto::{Fact, TicketRef},
    id_valid,
};
use checklist_store_core::Error;
use serde_json::Value;

pub(crate) const MAX_FACTS: usize = 40;
pub(crate) const MAX_REVISIONS: usize = 100;
pub(crate) const MAX_RICH_BLOCKS: usize = 32;
pub(crate) const MAX_CHECKS: usize = 200;
pub(crate) const MAX_MEASURES: usize = 200;
pub(crate) const MAX_FILES: usize = 1_000;
pub(crate) const MAX_SOURCE_RUNS: usize = 50;
pub(crate) const MAX_WARNINGS: usize = 100;
pub(crate) const MAX_CONVERSATIONS: usize = 100;
pub(crate) const MAX_DELIVERY_STEPS: usize = 100;

#[derive(sqlx::FromRow)]
pub(crate) struct TicketRefCols {
    ticket_id: Option<String>,
    ticket_key: Option<String>,
    ticket_title: Option<String>,
    ticket_status_name: Option<String>,
    ticket_status_category: Option<String>,
}

impl TicketRefCols {
    pub(crate) fn into_ref(self, project_id: &str) -> Option<TicketRef> {
        let id = self.ticket_id.filter(|v| id_valid(v))?;
        let key = self.ticket_key.filter(|v| id_valid(v))?;
        Some(TicketRef {
            id,
            project_id: project_id.to_owned(),
            key,
            title: self.ticket_title.unwrap_or_default(),
            status_name: opt_non_empty(self.ticket_status_name.as_deref())
                .unwrap_or_else(|| "Unknown".to_owned()),
            status_category: normalize_category(self.ticket_status_category.as_deref()),
        })
    }
}

pub(crate) fn json_bytes(value: &Value) -> Result<usize, Error> {
    let mut count = ByteCount(0);
    serde_json::to_writer(&mut count, value).map_err(|_| Error::Conflict)?;
    Ok(count.0)
}

struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn opt_non_empty(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn clean_id(raw: Option<&str>, fallback: &str) -> String {
    raw.map(str::trim)
        .filter(|s| id_valid(s))
        .unwrap_or(fallback)
        .to_owned()
}

pub(crate) fn opt_id(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| id_valid(s))
        .map(str::to_owned)
}

pub(crate) fn clean_digest(raw: Option<&str>) -> Option<String> {
    let text = raw?.trim();
    if text.len() != 64 {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    lower
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        .then_some(lower)
}

pub(crate) fn clean_revision(raw: Option<i64>) -> Option<String> {
    raw.filter(|v| *v > 0).map(|v| v.to_string())
}

pub(crate) fn clean_timestamp(raw: Option<&str>) -> Option<String> {
    let text = raw?.trim();
    (!text.is_empty() && text.len() <= 64 && !text.contains('\0')).then(|| text.to_owned())
}

pub(crate) fn normalize_timestamp(raw: Option<&str>) -> Option<String> {
    let text = clean_timestamp(raw)?;
    if text.bytes().all(|b| b.is_ascii_digit()) {
        return text.parse::<i64>().ok().and_then(unix_to_rfc3339);
    }
    Some(text)
}

pub(crate) fn normalize_timestamp_value(value: &Value) -> Option<String> {
    if let Some(secs) = value.as_i64() {
        return unix_to_rfc3339(secs);
    }
    if let Some(secs) = value.as_f64().filter(|v| v.is_finite() && *v >= 0.0) {
        return unix_to_rfc3339(secs as i64);
    }
    normalize_timestamp(value.as_str())
}

pub(crate) fn clean_file_role(raw: Option<&str>) -> Option<String> {
    match raw.map(str::trim) {
        Some(role @ ("build" | "state" | "screenshot" | "log")) => Some(role.to_owned()),
        _ => None,
    }
}

pub(crate) fn normalize_category(raw: Option<&str>) -> String {
    match raw.map(str::trim) {
        Some(
            cat @ ("queued" | "active" | "review" | "blocked" | "parked" | "done" | "canceled"
            | "cancelled" | "completed" | "ready" | "draft" | "in_progress" | "in_review"
            | "working" | "unknown"),
        ) => cat.to_owned(),
        _ => "unknown".to_owned(),
    }
}

pub(crate) fn push_fact(facts: &mut Vec<Fact>, name: &str, value: impl Into<String>) {
    let value = value.into();
    if !value.trim().is_empty() {
        facts.push(Fact {
            name: name.to_owned(),
            value,
        });
    }
}

pub(crate) fn cap_facts(facts: &mut Vec<Fact>, extra_notes: Vec<String>) {
    let mut notes = extra_notes;
    if facts.len() > MAX_FACTS || (!notes.is_empty() && facts.len() >= MAX_FACTS) {
        let keep = MAX_FACTS - 1;
        if facts.len() > keep {
            notes.push(format!("{} additional facts omitted", facts.len() - keep));
            facts.truncate(keep);
        }
    }
    if !notes.is_empty() {
        facts.push(Fact {
            name: "More".to_owned(),
            value: notes.join("; "),
        });
    }
}

/// Format Unix epoch seconds as RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`) without extra crates.
pub(crate) fn unix_to_rfc3339(secs: i64) -> Option<String> {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    if !(1970..=9999).contains(&year) {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_to_rfc3339_formats_epoch_leap_days_and_target_date() {
        assert_eq!(unix_to_rfc3339(0).as_deref(), Some("1970-01-01T00:00:00Z"));
        assert_eq!(
            unix_to_rfc3339(1_709_164_800).as_deref(),
            Some("2024-02-29T00:00:00Z")
        );
        assert_eq!(
            unix_to_rfc3339(1_798_304_400).as_deref(),
            Some("2026-12-26T17:00:00Z")
        );
    }

    #[test]
    fn normalize_timestamp_converts_unix_epochs_and_preserves_rfc3339() {
        assert_eq!(
            normalize_timestamp(Some("1798304400")).as_deref(),
            Some("2026-12-26T17:00:00Z")
        );
        assert_eq!(
            normalize_timestamp(Some("2026-12-26T17:00:00Z")).as_deref(),
            Some("2026-12-26T17:00:00Z")
        );
        assert_eq!(
            normalize_timestamp_value(&serde_json::json!(1_798_304_460)).as_deref(),
            Some("2026-12-26T17:01:00Z")
        );
        assert_eq!(
            normalize_timestamp_value(&serde_json::json!(1_798_304_520.0)).as_deref(),
            Some("2026-12-26T17:02:00Z")
        );
        assert_eq!(normalize_timestamp_value(&Value::Null), None);
    }

    #[test]
    fn cap_facts_enforces_ceiling_and_records_truncation_notice() {
        let mut facts = (0..45)
            .map(|i| Fact {
                name: format!("F{i}"),
                value: format!("{i}"),
            })
            .collect();
        cap_facts(&mut facts, vec!["2 checks omitted".into()]);
        assert_eq!(facts.len(), MAX_FACTS);
        assert_eq!(facts.last().unwrap().name, "More");
        assert!(facts.last().unwrap().value.contains("2 checks omitted"));
        assert!(
            facts
                .last()
                .unwrap()
                .value
                .contains("6 additional facts omitted")
        );
    }
}
