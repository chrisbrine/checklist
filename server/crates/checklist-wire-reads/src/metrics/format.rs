//! Prometheus text exposition formatting helpers (`CL-1020`).

use std::fmt::{self, Write as _};

/// Bounded external integration provider label.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum ProviderLabel {
    Github = 0,
    Gitea = 1,
    Sentry = 2,
    Other = 3,
}

impl ProviderLabel {
    pub const COUNT: usize = 4;
    pub const ALL: [Self; Self::COUNT] = [Self::Github, Self::Gitea, Self::Sentry, Self::Other];

    pub fn from_id(provider_id: &str) -> Self {
        match provider_id {
            "github" => Self::Github,
            "gitea" => Self::Gitea,
            "sentry" => Self::Sentry,
            _ => Self::Other,
        }
    }

    pub const fn as_str(self) -> &'static str {
        const LABELS: [&str; ProviderLabel::COUNT] = ["github", "gitea", "sentry", "other"];
        LABELS[self as usize]
    }
}

/// Fixed upper bounds (seconds) matching `AtomicHistogram` buckets.
pub(super) const LATENCY_BUCKET_LABELS: [&str; 11] = [
    "0.005", "0.01", "0.025", "0.05", "0.1", "0.25", "0.5", "1", "2.5", "5", "10",
];

/// Return true when an operator `GET /metrics` request has no query or body framing.
pub fn valid_operator_metrics_request(
    has_query: bool,
    has_transfer_encoding: bool,
    content_length: Option<&[u8]>,
) -> bool {
    !has_query && !has_transfer_encoding && content_length.is_none_or(|v| v == b"0")
}

/// Write Prometheus `# HELP` and `# TYPE` metadata lines.
pub fn write_header(out: &mut String, name: &str, help: &str, kind: &str) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
}

/// Write a single Prometheus sample line with proper label escaping.
pub fn write_sample(
    out: &mut String,
    name: &str,
    labels: &[(&str, &str)],
    value: impl fmt::Display,
) {
    out.push_str(name);
    if !labels.is_empty() {
        out.push('{');
        write_label_list(out, labels);
        out.push('}');
    }
    let _ = writeln!(out, " {value}");
}

/// Render a pre-snapshotted 12-slot histogram with strictly monotonic cumulative buckets.
pub fn write_histogram_snapshot(
    out: &mut String,
    name: &str,
    labels: &[(&str, &str)],
    buckets: &[u64; 12],
    sum_micros: u64,
) {
    let bucket_metric = format!("{name}_bucket");
    let mut cumulative = 0_u64;
    for (idx, bound) in LATENCY_BUCKET_LABELS.iter().enumerate() {
        cumulative = cumulative.saturating_add(buckets[idx]);
        write_sample_with_extra(out, &bucket_metric, labels, ("le", bound), cumulative);
    }
    let total = cumulative.saturating_add(buckets[11]);
    write_sample_with_extra(out, &bucket_metric, labels, ("le", "+Inf"), total);
    let secs = (sum_micros as f64) / 1_000_000.0;
    let sum_metric = format!("{name}_sum");
    let count_metric = format!("{name}_count");
    write_sample(out, &sum_metric, labels, format_args!("{secs:.6}"));
    write_sample(out, &count_metric, labels, total);
}

pub(super) fn write_sample_with_extra(
    out: &mut String,
    name: &str,
    base: &[(&str, &str)],
    extra: (&str, &str),
    value: impl fmt::Display,
) {
    out.push_str(name);
    out.push('{');
    write_label_list(out, base);
    if !base.is_empty() {
        out.push(',');
    }
    write_label_pair(out, extra.0, extra.1);
    let _ = writeln!(out, "}} {value}");
}

fn write_label_list(out: &mut String, labels: &[(&str, &str)]) {
    for (idx, (key, val)) in labels.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        write_label_pair(out, key, val);
    }
}

fn write_label_pair(out: &mut String, key: &str, value: &str) {
    out.push_str(key);
    out.push_str("=\"");
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out.push('"');
}
