use super::{
    MEDIA_FILTER_BYTES, MediaSameAs, MediaSort, MediaView, PAGE_BYTES, ReadKind, ReadPath,
    ReadQuery, SMALL_PAGE_BYTES, TARGET_BYTES,
    dto::{Change, MediaSuggestion, MediaValue, Projection},
};
use crate::browser_selector;
use serde_json::json;

fn b64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        }
    }
    out
}

struct RouteCase {
    path: String,
    kind: ReadKind,
    object: Option<&'static str>,
    item: Option<&'static str>,
    paged: bool,
    cap: usize,
}

fn route_case(
    p: &str,
    suffix: &str,
    kind: ReadKind,
    ids: (Option<&'static str>, Option<&'static str>),
    paged: bool,
    cap: usize,
) -> RouteCase {
    RouteCase {
        path: format!("/v1/projects/{p}/media/{suffix}"),
        kind,
        object: ids.0,
        item: ids.1,
        paged,
        cap,
    }
}

fn seven_media_route_cases(p: &str) -> [RouteCase; 7] {
    [
        route_case(
            p,
            "types",
            ReadKind::MediaTypes,
            (None, None),
            true,
            SMALL_PAGE_BYTES,
        ),
        route_case(
            p,
            "rounds",
            ReadKind::MediaRounds,
            (None, None),
            true,
            SMALL_PAGE_BYTES,
        ),
        route_case(
            p,
            "rounds/r-1",
            ReadKind::MediaRoundHeader,
            (Some("r-1"), None),
            false,
            PAGE_BYTES,
        ),
        route_case(
            p,
            "rounds/r-1/items",
            ReadKind::MediaItems,
            (Some("r-1"), None),
            true,
            PAGE_BYTES,
        ),
        route_case(
            p,
            "rounds/r-1/counts",
            ReadKind::MediaItemCounts,
            (Some("r-1"), None),
            false,
            SMALL_PAGE_BYTES,
        ),
        route_case(
            p,
            "rounds/r-1/items/i-1",
            ReadKind::MediaItemRead,
            (Some("r-1"), Some("i-1")),
            false,
            PAGE_BYTES,
        ),
        route_case(
            p,
            "rounds/r-1/items/i-1/examples",
            ReadKind::MediaExamples,
            (Some("r-1"), Some("i-1")),
            true,
            PAGE_BYTES,
        ),
    ]
}

#[test]
fn recognizes_all_seven_media_routes_with_item_scoping() {
    let p = browser_selector::encode("proj-1").unwrap();
    for c in seven_media_route_cases(&p) {
        let parsed = ReadPath::recognize(&c.path).expect(&c.path);
        assert_eq!(parsed.kind, c.kind);
        assert_eq!(parsed.project, Some(p.as_str()));
        assert_eq!(parsed.object, c.object);
        assert_eq!(parsed.item, c.item);
        assert_eq!(parsed.kind.paged(), c.paged);
        let q = ReadQuery::parse(c.kind, None).unwrap();
        assert!(c.kind.cacheable(&q));
        assert_eq!(c.kind.byte_limit(&q), c.cap);
    }
    assert!(ReadPath::recognize(&format!("/v1/projects/{p}/media")).is_none());
    let extra = format!("/v1/projects/{p}/media/rounds/r-1/items/i-1/extra");
    assert!(ReadPath::recognize(&extra).is_none());
}

fn padded_max_filter_json() -> String {
    let note_ids: Vec<String> = (0..15)
        .map(|idx| format!("{idx:02}_{}", "n".repeat(509)))
        .collect();
    let mut s = serde_json::to_string(&json!({
        "has_note": true,
        "note_item_ids": note_ids,
    }))
    .unwrap();
    assert!(s.len() <= MEDIA_FILTER_BYTES);
    let pad = MEDIA_FILTER_BYTES - s.len();
    s.insert_str(s.len() - 1, &" ".repeat(pad));
    assert_eq!(s.len(), MEDIA_FILTER_BYTES);
    s
}

#[test]
fn longest_legal_media_addresses_fit_inside_target_bytes_with_owner_prefix() {
    let owner = "/v1/owner/web";
    let p = browser_selector::encode(&"p".repeat(512)).unwrap();
    let seg = "%20".repeat(512);
    let cur = "A".repeat(59);
    let max_filter = b64url(padded_max_filter_json().as_bytes());
    assert!(max_filter.len() <= 10_923);
    let match_json = serde_json::to_vec(&vec![
        format!("a,{}", "x".repeat(510)),
        format!("b,{}", "y".repeat(510)),
        format!("c,{}", "z".repeat(510)),
    ])
    .unwrap();
    let max_match = b64url(&match_json);
    let urls = [
        format!(
            "{owner}/v1/projects/{p}/media/rounds/{seg}/items?filter={max_filter}&limit=50&cursor={cur}"
        ),
        format!(
            "{owner}/v1/projects/{p}/media/rounds/{seg}/counts?filter={max_filter}&item_id={seg}"
        ),
        format!(
            "{owner}/v1/projects/{p}/media/rounds/{seg}/items/{seg}/examples?match={max_match}&limit=8&cursor={cur}"
        ),
        format!(
            "{owner}/v1/projects/{p}/media/rounds?type_id={seg}&state=archived&limit=50&cursor={cur}"
        ),
        format!("{owner}/v1/projects/{p}/media/rounds/{seg}?directions={cur}"),
    ];
    for url in urls {
        assert!(
            url.len() <= TARGET_BYTES,
            "exceeded TARGET_BYTES: {}",
            url.len()
        );
    }
}

#[test]
fn header_cursors_and_over_limit_filter_are_enforced() {
    let cur = "A".repeat(59);
    let max_json = padded_max_filter_json();
    let max_filter = b64url(max_json.as_bytes());
    assert!(
        ReadQuery::parse(
            ReadKind::MediaRoundHeader,
            Some(&format!("directions={cur}"))
        )
        .is_ok()
    );
    assert!(ReadQuery::parse(ReadKind::MediaRoundHeader, Some(&format!("tickets={cur}"))).is_ok());
    let both = format!("directions={cur}&tickets={cur}");
    assert!(ReadQuery::parse(ReadKind::MediaRoundHeader, Some(&both)).is_err());
    let header_q =
        ReadQuery::parse(ReadKind::MediaRoundHeader, Some(&format!("tickets={cur}"))).unwrap();
    assert!(!header_q.without_cursor().has("tickets"));
    let items_q = format!("filter={max_filter}&limit=50&cursor={cur}");
    assert!(ReadQuery::parse(ReadKind::MediaItems, Some(&items_q)).is_ok());

    let mut over_json = max_json;
    over_json.insert(over_json.len() - 2, ' ');
    assert_eq!(over_json.len(), MEDIA_FILTER_BYTES + 1);
    let over_filter = b64url(over_json.as_bytes());
    let over_q = format!("filter={over_filter}");
    assert!(ReadQuery::parse(ReadKind::MediaItems, Some(&over_q)).is_err());
}

fn sample_media_view() -> MediaView {
    MediaView {
        dispositions: vec!["pending".into(), "excluded".into()],
        same_as: Some(MediaSameAs {
            item_id: "item-1".into(),
            field_ids: vec!["a,b".into(), "direction".into()],
        }),
        suggestions: Some("no_changes_requested".into()),
        has_note: Some(true),
        note_item_ids: vec!["item-2".into()],
        columns: vec!["a,b".into()],
        group_by: vec!["character".into(), "action".into()],
        sort: vec![
            MediaSort {
                field_id: Some("direction".into()),
                key: None,
                order: Some("declared_choice_order".into()),
            },
            MediaSort {
                field_id: None,
                key: Some("title".into()),
                order: Some("descending".into()),
            },
        ],
    }
}

#[test]
fn validates_media_view_and_match_field_queries() {
    let view = sample_media_view();
    let encoded = b64url(&serde_json::to_vec(&view).unwrap());
    let q = ReadQuery::parse(ReadKind::MediaItems, Some(&format!("filter={encoded}"))).unwrap();
    assert_eq!(q.media_filter().unwrap(), view);

    let bad_note = b64url(br#"{"note_item_ids":["item-1"]}"#);
    assert!(ReadQuery::parse(ReadKind::MediaItems, Some(&format!("filter={bad_note}"))).is_err());
    let bad_key = b64url(br#"{"sort":[{"key":"title","order":"declared_choice_order"}]}"#);
    assert!(ReadQuery::parse(ReadKind::MediaItems, Some(&format!("filter={bad_key}"))).is_err());

    let comma_match = b64url(br#"["field,with,comma","other"]"#);
    let ex_q = ReadQuery::parse(
        ReadKind::MediaExamples,
        Some(&format!("match={comma_match}&limit=8")),
    )
    .unwrap();
    assert_eq!(
        ex_q.match_fields().unwrap(),
        vec!["field,with,comma", "other"]
    );
    assert!(ReadQuery::parse(ReadKind::MediaExamples, Some("limit=9")).is_err());
}

#[test]
fn media_suggestions_values_and_projection_round_trip() {
    let legacy: MediaSuggestion =
        serde_json::from_value(json!({"disposition":"accepted","note":"ok","source":"agent"}))
            .unwrap();
    assert_eq!(
        serde_json::to_value(&legacy).unwrap(),
        json!({"disposition":"accepted","note":"ok","source":"agent"})
    );
    let full = MediaSuggestion {
        id: Some("s-1".into()),
        disposition: "excluded".into(),
        note: "skip".into(),
        source: "check".into(),
        candidate: Some(2),
        author: Some("Recorded worker".into()),
    };
    assert_eq!(serde_json::to_value(&full).unwrap()["candidate"], 2);
    assert_eq!(
        serde_json::from_value::<MediaValue>(json!(42.5)).unwrap(),
        MediaValue::Number(42.5)
    );
    let change = Change {
        project_id: "p1".into(),
        projection: Projection::Projects,
        projections: vec![
            Projection::Projects,
            Projection::Tickets,
            Projection::Triages,
            Projection::Epics,
            Projection::Policy,
            Projection::Taxonomy,
            Projection::NeedsYou,
            Projection::Agents,
            Projection::Received,
            Projection::History,
            Projection::Media,
            Projection::Integration,
        ],
        tickets: vec![],
    };
    assert!(change.valid());
}
