//! Section completeness, lower-bound count tracking, and continuation sealing for `my_work` (CL-721).

use super::MAX_PROJECTS;
use super::cursor::{ContinuationSigner, DeliveryWatermark, MyWorkCursor};
use super::delivery::PreparedDeliveries;
use super::queries::{DELIVERY_SCAN_LIMIT, PagedValues};
use checklist_store_projects::ReadError;
use serde_json::{Map, Value, json};

#[derive(Clone, Debug, Default)]
pub(super) struct SectionMeta {
    pub(super) returned: usize,
    pub(super) count: usize,
    pub(super) is_lower_bound: bool,
    pub(super) has_more: bool,
    pub(super) next_cursor: Option<String>,
    pub(super) continuation: Option<Value>,
}

impl SectionMeta {
    fn new(
        returned: usize,
        count: usize,
        lb: bool,
        more: bool,
        pair: Option<(String, Value)>,
    ) -> Self {
        let (next_cursor, continuation) = pair.map_or((None, None), |(t, a)| (Some(t), Some(a)));
        Self {
            returned,
            count,
            is_lower_bound: lb,
            has_more: more,
            next_cursor,
            continuation,
        }
    }

    pub(super) fn to_json(&self) -> Value {
        json!({
            "returned": self.returned, "count": self.count, "exact": !self.is_lower_bound,
            "is_lower_bound": self.is_lower_bound, "has_more": self.has_more,
            "next_cursor": self.next_cursor, "continuation": self.continuation,
        })
    }
}

pub(super) struct DeliverySliceMeta {
    pub(super) sections: [SectionMeta; 4], // owner_dirs, expected_replies, needs_attention, ordinary
    pub(super) urgent_cont: Option<Value>,
    pub(super) proj_cont: Option<(String, Value)>,
}

pub(super) fn build_delivery_meta(
    signer: &ContinuationSigner<'_>,
    base: &MyWorkCursor,
    p: &PreparedDeliveries,
    proj_trunc: bool,
    (ret, ord_wm): ([usize; 4], Option<&DeliveryWatermark>),
) -> Result<DeliverySliceMeta, ReadError> {
    let pc = MyWorkCursor {
        projects_offset: Some(base.projects_offset() + MAX_PROJECTS),
        ..MyWorkCursor::default()
    };
    let proj_cont = proj_trunc.then(|| signer.seal(&pc)).transpose()?;
    let scan_cont = seal_urgent_scan(signer, base, p)?;
    let fb = scan_cont.as_ref().or(proj_cont.as_ref());
    let bound = p.queued_scan_truncated || p.acked_scan_truncated || proj_trunc;
    let specs = [
        ("owner_directions", ret[0], p.owner_directions.len()),
        ("pending_replies_owed", ret[1], p.expected_replies.len()),
        ("needs_attention", ret[2], p.needs_attention.len()),
    ];
    let mut s = Vec::with_capacity(4);
    for (name, r, total) in specs {
        let off = base.section_offset(name) as usize;
        let more = total > off + r;
        let pair = if more {
            Some(signer.seal_section(base, name, (off + r) as i64)?)
        } else if bound {
            fb.cloned()
        } else {
            None
        };
        s.push(SectionMeta::new(r, total, bound, more || bound, pair));
    }
    s.push(ordinary_sec(
        signer,
        base,
        p,
        (ret[3], ord_wm),
        proj_cont.as_ref(),
    )?);
    let sections: [SectionMeta; 4] = s.try_into().unwrap_or_default();
    let urgent_cont = fb.map(|(_, act)| act.clone());
    Ok(DeliverySliceMeta {
        sections,
        urgent_cont,
        proj_cont,
    })
}

fn seal_urgent_scan(
    signer: &ContinuationSigner<'_>,
    base: &MyWorkCursor,
    p: &PreparedDeliveries,
) -> Result<Option<(String, Value)>, ReadError> {
    if !p.queued_scan_truncated && !p.acked_scan_truncated {
        return Ok(None);
    }
    let wm = |t: bool, w: &Option<DeliveryWatermark>| if t { w.clone() } else { None };
    let c = MyWorkCursor {
        projects_offset: base.projects_offset,
        queued_before: wm(p.queued_scan_truncated, &p.queued_last_watermark),
        queued_exhausted: !p.queued_scan_truncated,
        acked_before: wm(p.acked_scan_truncated, &p.acked_last_watermark),
        acked_exhausted: !p.acked_scan_truncated,
        section: Some("urgent_messages".into()),
        ..MyWorkCursor::default()
    };
    signer.seal(&c).map(Some)
}

fn ordinary_sec(
    signer: &ContinuationSigner<'_>,
    base: &MyWorkCursor,
    p: &PreparedDeliveries,
    (ret, last_wm): (usize, Option<&DeliveryWatermark>),
    proj_cont: Option<&(String, Value)>,
) -> Result<SectionMeta, ReadError> {
    let total = p.ordinary.len();
    let lb = p.queued_scan_truncated || proj_cont.is_some();
    let wm = last_wm.or(p.queued_last_watermark.as_ref());
    let pair = if (total > ret || p.queued_scan_truncated)
        && let Some(w) = wm
    {
        let c = MyWorkCursor {
            projects_offset: base.projects_offset,
            queued_before: Some(w.clone()),
            acked_exhausted: true,
            section: Some("ordinary_messages".into()),
            ..MyWorkCursor::default()
        };
        Some(signer.seal(&c)?)
    } else {
        proj_cont.cloned()
    };
    Ok(SectionMeta::new(ret, total, lb, total > ret || lb, pair))
}

pub(super) fn paged_section(
    signer: &ContinuationSigner<'_>,
    base: &MyWorkCursor,
    name: &str,
    pv: &PagedValues,
    proj_cont: Option<&(String, Value)>,
) -> Result<SectionMeta, ReadError> {
    if name == "eligible_suggestions" && !signer.include_suggestions {
        return Ok(SectionMeta::default());
    }
    let lb = pv.has_more || proj_cont.is_some();
    let pair = if pv.has_more && name == "eligible_suggestions" {
        Some(signer.seal_suggestions(pv.next_offset)?)
    } else if pv.has_more {
        Some(signer.seal_section(base, name, pv.next_offset)?)
    } else {
        proj_cont.cloned()
    };
    let n = pv.items.len();
    Ok(SectionMeta::new(n, n, lb, lb, pair))
}

pub(super) fn build_completeness(
    p: &PreparedDeliveries,
    proj_trunc: bool,
    sections: &[(&'static str, &SectionMeta)],
    lower_bounds: Vec<&'static str>,
    cont: Option<Value>,
) -> (Value, Value, bool) {
    let unchecked = p.queued_scan_truncated || p.acked_scan_truncated || proj_trunc;
    let mut map = Map::new();
    let mut inc = Vec::new();
    for &(name, meta) in sections {
        map.insert(name.to_owned(), meta.to_json());
        if meta.has_more || meta.is_lower_bound {
            inc.push(name);
        }
    }
    const NON_WORK: &[&str] = &[
        "ordinary_messages",
        "needs_attention",
        "outstanding_replies",
        "waits",
    ];
    let work_inc = sections
        .iter()
        .any(|&(n, m)| m.has_more && !NON_WORK.contains(&n));
    let comp = json!({
        "complete": inc.is_empty() && !unchecked, "queue_complete": !unchecked && !work_inc,
        "urgent_candidates_unchecked": unchecked, "delivery_scan_limit": DELIVERY_SCAN_LIMIT,
        "queued_deliveries_scanned": p.queued_scanned, "queued_scan_truncated": p.queued_scan_truncated,
        "acknowledged_deliveries_scanned": p.acked_scanned, "acknowledged_scan_truncated": p.acked_scan_truncated,
        "projects_truncated": proj_trunc, "incomplete_sections": inc,
        "lower_bound_counts": lower_bounds, "continuation": cont,
    });
    (comp, Value::Object(map), unchecked)
}
