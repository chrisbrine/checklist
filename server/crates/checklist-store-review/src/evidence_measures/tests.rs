use super::*;

#[test]
fn oversized_snapshot_keeps_current_warnings() {
    let measures: Vec<_> = (0..100)
        .map(|index| {
            json!({"name":format!("{}{:03}", "m".repeat(197), index),
                "unit":"u".repeat(80),"before":1,"after":2,"limit":1})
        })
        .collect();
    let snapshot = |id, is_current| Snapshot {
        data: json!({"source_id":id,"manifest_id":id,"measures":measures}),
        is_current,
    };
    let result = project_snapshots(vec![snapshot("current", true), snapshot("older", false)]);
    assert_eq!(result["truncated"], true);
    let warnings = result["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 100);
    assert!(warnings.iter().all(|row| row["source_id"] == "current"));
    assert!(result.to_string().len() < MAX_BYTES);
}
