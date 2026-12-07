use super::*;
use axum::http::Extensions;
use checklist_domain::{identity::encode_secret, media_authoring::canonical_query_filter};

#[test]
fn decision_routes_decode_their_canonical_compound_field() {
    let ext = Extensions::new();
    for (method, field, value, invalid) in [
        (
            Method::ApprovedExamples,
            "examples",
            json!({"enabled":false}),
            json!([]),
        ),
        (
            Method::ReworkPreview,
            "items",
            json!([{"item_id":"item"}]),
            json!([false]),
        ),
    ] {
        let read = |filter: Value, extra: &str| {
            let wire = encode_secret(&canonical_query_filter(&filter).unwrap());
            let uri = format!("/?round_id=round&filter={wire}{extra}")
                .parse()
                .unwrap();
            read_query(&uri, method, &mut QueryJson::new(&ext))
        };
        let filter = json!({field: value});
        assert_eq!(read(filter.clone(), "").unwrap()[field], value);
        assert!(read(json!({field: invalid}), "").is_err());
        assert!(read(filter, &format!("&{field}=%7B%7D")).is_err());
    }
}
