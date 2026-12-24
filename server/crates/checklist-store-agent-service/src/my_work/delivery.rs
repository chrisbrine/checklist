//! Recipient, generation, role, and reply-obligation filtering plus role-preserving
//! deduplication for `my_work` deliveries (CL-721).

use super::cursor::DeliveryWatermark;
use checklist_domain::communication::{
    expected_response::session_owes_reply, message_semantics::MessagePurpose,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use time::OffsetDateTime;

#[derive(Clone, Debug, sqlx::FromRow)]
pub(super) struct DeliveryRow {
    pub(super) delivery_id: String,
    pub(super) message_id: String,
    pub(super) project_id: String,
    pub(super) origin: String,
    pub(super) kind: String,
    pub(super) requires_action: bool,
    pub(super) addressed: bool,
    pub(super) recipient_role: Option<String>,
    pub(super) delivery_state: String,
    pub(super) acknowledged: bool,
    pub(super) purpose: Option<String>,
    pub(super) expected_response: Option<Value>,
    pub(super) raw_created_at: OffsetDateTime,
    pub(super) recipient_grant_gen: Option<String>,
    pub(super) visible: bool,
    pub(super) fields: Value,
}

impl DeliveryRow {
    pub(super) fn watermark(&self) -> DeliveryWatermark {
        DeliveryWatermark::new(
            self.raw_created_at,
            self.delivery_id.clone(),
            self.project_id.clone(),
        )
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ScannedDeliveries {
    pub(super) rows: Vec<DeliveryRow>,
    pub(super) scanned_count: usize,
    pub(super) scan_truncated: bool,
    pub(super) last_watermark: Option<DeliveryWatermark>,
}

#[derive(Clone, Debug)]
pub(super) struct DeduplicatedDelivery {
    pub(super) primary: DeliveryRow,
    pub(super) delivery_ids: Vec<String>,
    pub(super) delivery_count: usize,
    pub(super) has_unread: bool,
    pub(super) expects_reply: bool,
    pub(super) active_owner_dir: bool,
    pub(super) watermark: DeliveryWatermark,
}

#[derive(Clone, Debug, Default)]
pub(super) struct PreparedDeliveries {
    pub(super) owner_directions: Vec<DeduplicatedDelivery>,
    pub(super) expected_replies: Vec<DeduplicatedDelivery>,
    pub(super) needs_attention: Vec<DeduplicatedDelivery>,
    pub(super) ordinary: Vec<DeduplicatedDelivery>,
    pub(super) unread_attention_count: usize,
    pub(super) queued_scanned: usize,
    pub(super) queued_scan_truncated: bool,
    pub(super) queued_last_watermark: Option<DeliveryWatermark>,
    pub(super) acked_scanned: usize,
    pub(super) acked_scan_truncated: bool,
    pub(super) acked_last_watermark: Option<DeliveryWatermark>,
}

pub(super) fn canonical_role(role: Option<&str>) -> &str {
    match role {
        Some("registered_child" | "holder" | "implementer") => "handler",
        Some("coordinator") => "triage_orchestrator",
        Some(other) => other,
        None => "",
    }
}

pub(super) fn prepare_deliveries(
    q: ScannedDeliveries,
    a: ScannedDeliveries,
    sid: &str,
    grants: &BTreeMap<String, i64>,
) -> PreparedDeliveries {
    let mut out = PreparedDeliveries {
        queued_scanned: q.scanned_count,
        queued_scan_truncated: q.scan_truncated,
        queued_last_watermark: q.last_watermark,
        acked_scanned: a.scanned_count,
        acked_scan_truncated: a.scan_truncated,
        acked_last_watermark: a.last_watermark,
        ..PreparedDeliveries::default()
    };
    let groups = merge_by_role(q.rows, a.rows, grants);
    let exact = exact_role_matches(&groups, sid);
    for mut g in groups {
        let key = (g.primary.project_id.clone(), g.primary.message_id.clone());
        classify_group(&mut g, sid, exact.contains(&key), &mut out);
    }
    sort_prepared(&mut out);
    out
}

fn merge_by_role(
    q: Vec<DeliveryRow>,
    a: Vec<DeliveryRow>,
    grants: &BTreeMap<String, i64>,
) -> Vec<DeduplicatedDelivery> {
    let mut map: BTreeMap<(String, String, String), DeduplicatedDelivery> = BTreeMap::new();
    let rows = q
        .into_iter()
        .map(|r| (r, true))
        .chain(a.into_iter().map(|r| (r, false)));
    for (r, from_q) in rows {
        if !row_visible(&r, grants) {
            continue;
        }
        let unread = from_q && r.delivery_state == "queued" && !r.acknowledged;
        let role = canonical_role(r.recipient_role.as_deref()).to_owned();
        let key = (r.project_id.clone(), r.message_id.clone(), role);
        if let Some(e) = map.get_mut(&key) {
            merge_dup(e, r, unread);
            continue;
        }
        let wm = r.watermark();
        let delivery_ids = vec![r.delivery_id.clone()];
        map.insert(
            key,
            DeduplicatedDelivery {
                primary: r,
                delivery_ids,
                delivery_count: 1,
                has_unread: unread,
                expects_reply: false,
                active_owner_dir: false,
                watermark: wm,
            },
        );
    }
    map.into_values().collect()
}

fn row_visible(r: &DeliveryRow, grants: &BTreeMap<String, i64>) -> bool {
    if !r.visible {
        return false;
    }
    let Some(raw) = r.recipient_grant_gen.as_deref() else {
        return true;
    };
    raw.parse::<i64>()
        .ok()
        .is_some_and(|g| grants.get(&r.project_id) == Some(&g))
}

fn merge_dup(e: &mut DeduplicatedDelivery, r: DeliveryRow, unread: bool) {
    if !e.delivery_ids.iter().any(|id| id == &r.delivery_id) {
        e.delivery_ids.push(r.delivery_id.clone());
        e.delivery_count += 1;
    }
    if !e.has_unread && unread {
        e.watermark = r.watermark();
        e.primary = r;
        e.has_unread = true;
    }
}

fn exact_role_matches(groups: &[DeduplicatedDelivery], sid: &str) -> BTreeSet<(String, String)> {
    groups
        .iter()
        .filter(|g| {
            let role = g.primary.recipient_role.as_deref();
            g.primary
                .expected_response
                .as_ref()
                .and_then(|e| e["recipients"].as_array())
                .is_some_and(|l| {
                    l.iter()
                        .any(|e| e["session_id"] == sid && role_match(e, role))
                })
        })
        .map(|g| (g.primary.project_id.clone(), g.primary.message_id.clone()))
        .collect()
}

fn role_match(e: &Value, role: Option<&str>) -> bool {
    let er = e["role"].as_str();
    er.is_none()
        || er == Some("all_recipients")
        || role.is_none()
        || role == Some("resumed_conversation")
        || canonical_role(er) == canonical_role(role)
}

fn owes_reply(exp: &Value, sid: &str, role: Option<&str>, has_exact: bool) -> bool {
    let open = matches!(
        exp["state"].as_str(),
        Some("pending" | "partially_answered")
    );
    if !open || exp["sender_session_id"] == sid {
        return false;
    }
    let norm = canonical_role(role);
    let roles: Vec<&str> = (!norm.is_empty()).then_some(norm).into_iter().collect();
    let Some(list) = exp["recipients"].as_array() else {
        return session_owes_reply(exp, sid, &roles);
    };
    let mine: Vec<&Value> = list.iter().filter(|e| e["session_id"] == sid).collect();
    if mine.is_empty() {
        return session_owes_reply(exp, sid, &roles);
    }
    let matched: Vec<&Value> = mine
        .iter()
        .copied()
        .filter(|e| role_match(e, role))
        .collect();
    if !matched.is_empty() {
        return matched.iter().any(|e| e["state"] == "pending");
    }
    exp["responsible_role"].is_null() && !has_exact && mine.iter().any(|e| e["state"] == "pending")
}

fn is_owner_direction(m: &DeliveryRow, unread: bool) -> bool {
    if unread {
        return m.origin == "human_ui" || m.kind == "direction";
    }
    m.origin == "human_ui" && m.requires_action && !m.addressed
}

fn is_unread_attention(m: &DeliveryRow, unread: bool) -> bool {
    unread
        && (m.requires_action
            || m.purpose
                .as_deref()
                .and_then(MessagePurpose::from_wire)
                .is_some_and(MessagePurpose::is_attention))
}

fn classify_group(
    g: &mut DeduplicatedDelivery,
    sid: &str,
    exact: bool,
    out: &mut PreparedDeliveries,
) {
    let m = &g.primary;
    let role = m.recipient_role.as_deref();
    let owes = m
        .expected_response
        .as_ref()
        .is_some_and(|e| owes_reply(e, sid, role, exact));
    let owner_dir = is_owner_direction(m, g.has_unread);
    let attn = owner_dir || owes || is_unread_attention(m, g.has_unread);
    g.expects_reply = owes;
    g.active_owner_dir = owner_dir;
    if owner_dir {
        out.owner_directions.push(g.clone());
    }
    if owes {
        out.expected_replies.push(g.clone());
    }
    if attn {
        out.unread_attention_count += usize::from(g.has_unread);
        out.needs_attention.push(g.clone());
    } else if g.has_unread {
        out.ordinary.push(g.clone());
    }
}

fn attn_rank(d: &DeduplicatedDelivery) -> u8 {
    if d.active_owner_dir {
        0
    } else if d.expects_reply {
        1
    } else {
        2
    }
}

fn cmp_desc(a: &DeduplicatedDelivery, b: &DeduplicatedDelivery) -> std::cmp::Ordering {
    let (aw, bw) = (&a.watermark, &b.watermark);
    (bw.ts_nanos, &bw.id, &bw.project_id).cmp(&(aw.ts_nanos, &aw.id, &aw.project_id))
}

fn sort_prepared(out: &mut PreparedDeliveries) {
    out.owner_directions.sort_by(cmp_desc);
    out.expected_replies.sort_by(cmp_desc);
    out.ordinary.sort_by(cmp_desc);
    out.needs_attention
        .sort_by(|a, b| attn_rank(a).cmp(&attn_rank(b)).then_with(|| cmp_desc(a, b)));
}
