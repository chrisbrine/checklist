//! Prioritization, message formatting, counts, and next-step recommendation for `my_work` (CL-643, CL-721).

mod format;

use super::completeness::{
    DeliverySliceMeta, SectionMeta, build_completeness, build_delivery_meta, paged_section,
};
use super::cursor::{ContinuationSigner, MyWorkCursor};
use super::delivery::{DeduplicatedDelivery, PreparedDeliveries};
use super::queries::{PagedValues, ProjectMeta};
use checklist_store_core::next_actions::{
    CallerCapabilities, enrich_section, format_idle, format_incomplete_scan,
    format_recommended_next_step,
};
use checklist_store_projects::ReadError;
use format::{attn_item, msg_row};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) struct AssembleInput<'a> {
    pub(super) explicit_project: Option<&'a str>,
    pub(super) limit: usize,
    pub(super) total_authorized_projects: usize,
    pub(super) projects_truncated: bool,
    pub(super) projects: BTreeMap<String, ProjectMeta>,
    pub(super) paged: BTreeMap<&'static str, PagedValues>,
    pub(super) deliveries: PreparedDeliveries,
    pub(super) coordination_waits: Value,
    pub(super) base_cursor: MyWorkCursor,
    pub(super) signer: ContinuationSigner<'a>,
}

impl AssembleInput<'_> {
    fn sec(&self, key: &str) -> &[Value] {
        self.paged.get(key).map_or(&[], |v| v.items.as_slice())
    }

    fn pv(&self, key: &str) -> &PagedValues {
        static EMPTY: PagedValues = PagedValues {
            items: Vec::new(),
            has_more: false,
            next_offset: 0,
        };
        self.paged.get(key).unwrap_or(&EMPTY)
    }
}

pub(super) fn assemble_reply(mut i: AssembleInput<'_>) -> Result<Value, ReadError> {
    let caps = CallerCapabilities::decode_rows(i.sec("_caller_capabilities"));
    for &name in PAGED_NAMES {
        if let Some(pv) = i.paged.get_mut(name) {
            enrich_section(name, &mut pv.items, &caps);
        }
    }
    let (cap, d, c) = (i.limit.max(1), &i.deliveries, &i.base_cursor);
    let off = |k| c.section_offset(k);
    let o = sl(&d.owner_directions, off("owner_directions"), cap);
    let r = sl(&d.expected_replies, off("pending_replies_owed"), cap);
    let a = sl(&d.needs_attention, off("needs_attention"), cap);
    let ord = &d.ordinary[..cap.min(d.ordinary.len())];
    let last_wm = ord.last().map(|x| &x.watermark);
    let ret = ([o.len(), r.len(), a.len(), ord.len()], last_wm);
    let dm = build_delivery_meta(&i.signer, c, d, i.projects_truncated, ret)?;
    let attention = build_attention(o, r, &i, &caps);
    let msgs = (
        a.iter().map(|x| msg_row(x, true, &caps)).collect(),
        ord.iter().map(|x| msg_row(x, false, &caps)).collect(),
    );
    let meta = build_meta(&i, &dm, attention.len())?;
    let rec = pick_recommended(&attention, &i, &meta);
    Ok(envelope(
        &i,
        (&dm, meta),
        (build_counts(&i), rec, attention),
        msgs,
    ))
}

fn sl(v: &[DeduplicatedDelivery], off: i64, cap: usize) -> &[DeduplicatedDelivery] {
    let start = (off as usize).min(v.len());
    &v[start..(start + cap).min(v.len())]
}

const ATTN_PAGED: &[&str] = &[
    "answered_requests",
    "returned_reviews",
    "blocked_coworkers",
    "failed_cleanups",
];

fn build_attention(
    owners: &[DeduplicatedDelivery],
    replies: &[DeduplicatedDelivery],
    i: &AssembleInput<'_>,
    caps: &CallerCapabilities,
) -> Vec<Value> {
    let mut out: Vec<Value> = owners.iter().map(|d| attn_item(d, true, caps)).collect();
    for k in ATTN_PAGED {
        out.extend(i.sec(k).iter().cloned());
    }
    out.extend(replies.iter().map(|d| attn_item(d, false, caps)));
    out.sort_by_key(|v| v["priority_rank"].as_i64().unwrap_or(99));
    out
}

type CompOut = (Value, Value, (bool, bool), Option<Value>);
struct MetaOut(CompOut, Option<Value>, bool, Option<String>);

const PAGED_NAMES: &[&str] = &[
    "answered_requests",
    "returned_reviews",
    "blocked_coworkers",
    "failed_cleanups",
    "outstanding_replies",
    "active_claims",
    "active_reviews",
    "eligible_reviews",
    "coordination",
    "waits",
    "planned_assignments",
    "eligible_suggestions",
];

fn build_meta(
    i: &AssembleInput<'_>,
    dm: &DeliverySliceMeta,
    attn_ret: usize,
) -> Result<MetaOut, ReadError> {
    let (sg, c) = (&i.signer, &i.base_cursor);
    let (s, fb, pc) = (&dm.0, dm.1.as_ref(), dm.2.as_ref());
    let mut pm = Vec::with_capacity(PAGED_NAMES.len());
    for &name in PAGED_NAMES {
        pm.push((name, paged_section(sg, c, name, i.pv(name), pc)?));
    }
    let attn_parts = [&s[0], &pm[0].1, &pm[1].1, &pm[2].1, &s[1], &pm[3].1];
    let am = combine_attn(attn_ret, &attn_parts, fb);
    let q_lb = i.deliveries.queued_scan_truncated || i.projects_truncated;
    let lbs = collect_lbs(&am, dm, &pm, q_lb);
    let mut list: Vec<(&str, &SectionMeta)> = vec![
        ("attention", &am),
        ("owner_directions", &s[0]),
        ("pending_replies_owed", &s[1]),
        ("needs_attention", &s[2]),
        ("ordinary_messages", &s[3]),
    ];
    list.extend(pm.iter().map(|(n, m)| (*n, m)));
    let u_cont = am.action().cloned().or_else(|| fb.map(|(_, a)| a.clone()));
    let co = build_completeness(
        &i.deliveries,
        i.projects_truncated,
        &list,
        lbs,
        u_cont.clone(),
    );
    let sugg = &pm[PAGED_NAMES.len() - 1].1;
    Ok(MetaOut(
        co,
        u_cont,
        sugg.has_more,
        sugg.cursor().map(str::to_owned),
    ))
}

fn combine_attn(
    returned: usize,
    list: &[&SectionMeta],
    fb: Option<&(String, Value)>,
) -> SectionMeta {
    let next = list
        .iter()
        .find(|m| m.local_more)
        .or_else(|| list.iter().find(|m| m.next.is_some()))
        .and_then(|m| m.next.clone())
        .or_else(|| fb.cloned());
    let count = list.iter().map(|m| m.count).sum();
    let lb = list.iter().any(|m| m.is_lower_bound);
    let more = list.iter().any(|m| m.has_more);
    let loc = list.iter().any(|m| m.local_more);
    SectionMeta::new((returned, count), (lb, more, loc), next)
}

fn collect_lbs(
    attn: &SectionMeta,
    dm: &DeliverySliceMeta,
    pm: &[(&'static str, SectionMeta)],
    q_bound: bool,
) -> Vec<&'static str> {
    let mut out = Vec::new();
    let pairs = [
        (attn.is_lower_bound, "urgent_attention"),
        (dm.0[0].is_lower_bound, "owner_directions"),
        (dm.0[1].is_lower_bound, "pending_replies_owed"),
    ];
    out.extend(pairs.into_iter().filter_map(|(f, k)| f.then_some(k)));
    out.extend(pm.iter().filter(|(_, m)| m.is_lower_bound).map(|(n, _)| {
        if *n == "coordination" {
            "coordination_triages"
        } else {
            *n
        }
    }));
    if q_bound {
        out.extend(["unread_messages_attention", "unread_messages_ordinary"]);
    }
    out
}

fn build_counts(i: &AssembleInput<'_>) -> Value {
    let (od, owed) = (
        i.deliveries.owner_directions.len(),
        i.deliveries.expected_replies.len(),
    );
    let n = |k| i.sec(k).len();
    let urgent = od + owed + ATTN_PAGED.iter().copied().map(n).sum::<usize>();
    let cw = |k| i.coordination_waits[k].as_array().map_or(0, Vec::len);
    json!({
        "urgent_attention": urgent, "owner_directions": od, "answered_requests": n("answered_requests"),
        "returned_reviews": n("returned_reviews"), "blocked_coworkers": n("blocked_coworkers"),
        "failed_cleanups": n("failed_cleanups"),
        "pending_replies_owed": owed, "outstanding_replies": n("outstanding_replies"),
        "active_claims": n("active_claims"), "active_reviews": n("active_reviews"),
        "eligible_reviews": n("eligible_reviews"), "coordination_triages": n("coordination"),
        "waits": n("waits"), "coordination_waits_outgoing": cw("outgoing"),
        "coordination_waits_incoming": cw("incoming"), "planned_assignments": n("planned_assignments"),
        "eligible_suggestions": n("eligible_suggestions"),
        "unread_messages_attention": i.deliveries.unread_attention_count,
        "unread_messages_ordinary": i.deliveries.ordinary.len()
    })
}

fn envelope(
    i: &AssembleInput<'_>,
    (dm, meta): (&DeliverySliceMeta, MetaOut),
    (counts, rec, attn): (Value, Value, Vec<Value>),
    (needs_attn, ord): (Vec<Value>, Vec<Value>),
) -> Value {
    let projs: Vec<_> = i
        .projects
        .values()
        .map(|p| json!({"id": p.id, "key_prefix": p.key_prefix, "name": p.name}))
        .collect();
    let (na, om) = (&dm.0[2], &dm.0[3]);
    let scope = json!({
        "project_id": i.explicit_project, "explicit_scope": i.explicit_project.is_some(),
        "include_suggestions": i.signer.include_suggestions,
        "project_count": projs.len(), "total_authorized_projects": i.total_authorized_projects,
        "projects_truncated": i.projects_truncated, "projects": projs
    });
    json!({
        "scope": scope, "counts": counts, "completeness": meta.0.0, "sections": meta.0.1,
        "recommended_next_step": rec, "attention": attn,
        "active_claims": i.sec("active_claims"), "active_reviews": i.sec("active_reviews"),
        "eligible_reviews": i.sec("eligible_reviews"), "coordination": i.sec("coordination"),
        "waits": i.sec("waits"), "coordination_waits": i.coordination_waits,
        "outstanding_replies": i.sec("outstanding_replies"),
        "messages": {
            "needs_attention": needs_attn, "ordinary": ord, "attention_count": i.deliveries.needs_attention.len(),
            "attention_is_lower_bound": na.is_lower_bound, "attention_has_more": na.has_more,
            "attention_next_cursor": na.cursor(), "ordinary_count": i.deliveries.ordinary.len(),
            "ordinary_is_lower_bound": om.is_lower_bound, "ordinary_has_more": om.has_more,
            "ordinary_next_cursor": om.cursor()
        },
        "planned_assignments": i.sec("planned_assignments"),
        "eligible_suggestions": {"items": i.sec("eligible_suggestions"), "has_more": meta.2, "next_cursor": meta.3}
    })
}

fn pick_recommended(attn: &[Value], i: &AssembleInput<'_>, meta: &MetaOut) -> Value {
    let (unchecked, queue_complete) = meta.0.2;
    if let Some(item) = attn.first() {
        return format_recommended_next_step(item, unchecked);
    }
    if unchecked {
        let msg = "Bounded scan stopped before checking all candidates; follow next_action to inspect remaining urgent work.";
        return format_incomplete_scan(i.explicit_project, true, msg, meta.1.as_ref());
    }
    let chosen = i
        .sec("coordination")
        .iter()
        .find(|t| t["recovery_required"] == true)
        .or_else(|| i.sec("active_claims").first())
        .or_else(|| i.sec("active_reviews").first())
        .or_else(|| i.sec("eligible_reviews").first())
        .or_else(|| {
            i.sec("planned_assignments")
                .iter()
                .find(|p| p["pickup_eligible"] == true)
        })
        .or_else(|| i.sec("eligible_suggestions").first());
    if let Some(item) = chosen {
        return format_recommended_next_step(item, false);
    }
    if !queue_complete {
        let msg = "Bounded work section stopped before checking all candidates; follow next_action to inspect remaining work.";
        return format_incomplete_scan(i.explicit_project, false, msg, meta.0.3.as_ref());
    }
    format_idle()
}
