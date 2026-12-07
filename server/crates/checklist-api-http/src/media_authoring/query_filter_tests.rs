use super::*;
use checklist_domain::{identity::encode_secret, media_authoring::canonical_query_filter};

#[test]
fn item_routes_decode_their_canonical_filter_and_list() {
    let ext = Extensions::new();
    for (method, filter) in [
        (
            Method::ItemPage,
            json!({"has_note":true,"list":{"sort":[]}}),
        ),
        (
            Method::ItemCounts,
            json!({"dispositions":["pending"],"list":{"group_by":[]}}),
        ),
    ] {
        let read = |value: &Value| {
            let wire = encode_secret(&canonical_query_filter(value).unwrap());
            let uri = format!("/?round_id=round&filter={wire}").parse().unwrap();
            query(&uri, method, &mut QueryJson::new(&ext))
        };
        let result = read(&filter).unwrap();
        assert_eq!(result["list"], filter["list"]);
        assert_eq!(result["filter"].as_object().unwrap().len(), 1);
        assert!(read(&json!({"list":"invalid"})).is_err());
    }
}
