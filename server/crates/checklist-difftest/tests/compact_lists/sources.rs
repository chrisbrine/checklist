use super::*;

async fn link_sources(case: &Case) {
    sqlx::query(
        "INSERT INTO checklist.external_items (
             id, provider_id, host, external_scope, external_id, external_key, short_ref,
             url, project_id, task_id, relation_kind, disposition, normalized_state,
             state_label, visibility, first_retrieved_at, observed_at, content_sha256,
             created_at, updated_at)
         SELECT 'item-'||n, 'fixture', 'example.invalid', 'app', n::text, 'app#'||n, '#'||n,
                'https://example.invalid/app/'||n, $1, 'cmp-1', 'linked', 'linked', 'open',
                'Open', 'private', now(), now(), decode(repeat('ab',32),'hex'), now(), now()
         FROM generate_series(1,2) n",
    )
    .bind(PROJECT)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
}

#[checklist_test_pg::pg_test]
async fn linked_source_is_compact_only_on_compact_rows() {
    let case = Case::new().await;
    seed(&case).await;
    link_sources(&case).await;
    let args = json!({"project_id":PROJECT,"keys":["CMP-1","CMP-2"]});
    let compact = list(&case, "task_list", args.clone()).await;
    assert_contract("task_list", &compact);
    assert_eq!(compact["total"], 2);
    let source = json!({"provider_name":"fixture","category":"issue_tracker","short_ref":"#1",
        "external_key":"app#1","state_label":"Open","more_count":1,"update_failed":false});
    assert_eq!(compact["tasks"][0]["source"], source);
    assert!(compact["tasks"][1].get("source").is_none());
    assert_eq!(
        compact["sources"],
        json!([{"id":"fixture","name":"fixture","count":1}])
    );
    let filtered = json!({"project_id":PROJECT,"source_provider":"fixture"});
    let linked = list(&case, "task_list", filtered.clone()).await;
    assert_contract("task_list", &linked);
    assert_eq!(linked["total"], 1);
    assert_eq!(linked["tasks"][0], compact["tasks"][0]);
    for input in [&args, &filtered] {
        assert_named_source(&case, input).await;
    }
    assert_empty_filter(&case).await;
    assert_source_scope(&case).await;
}

async fn assert_named_source(case: &Case, args: &Value) {
    let full = list(
        case,
        "task_list",
        with(args, json!({"detail_level":"full"})),
    )
    .await;
    let source = &full["tasks"][0]["source"];
    assert_eq!(source["url"], "https://example.invalid/app/1");
    assert_eq!(source["visibility"], "private");
    assert_eq!(source["provider_id"], "fixture");
    assert_eq!(source["normalized_state"], "open");
    assert!(source["observed_at"].is_string());
    for field in ["source", "title"] {
        let named = list(
            case,
            "task_list",
            with(args, json!({"detail_level":"compact","fields":[field]})),
        )
        .await;
        assert!(named.get("detail_level").is_none());
        assert_eq!(named["sources"], full["sources"]);
        let expected: Vec<_> = rows(&full, "tasks")
            .iter()
            .map(|row| restrict(row, &["id", "key", "revision", field]))
            .collect();
        assert_eq!(rows(&named, "tasks"), expected);
    }
}

async fn assert_empty_filter(case: &Case) {
    let args = json!({"project_id":PROJECT,"source_provider":"missing"});
    let empty = list(case, "task_list", args.clone()).await;
    assert_contract("task_list", &empty);
    assert_eq!(empty["tasks"], json!([]));
    let bad = list(
        case,
        "task_list",
        with(&args, json!({"fields":["sources"]})),
    )
    .await;
    assert_eq!(bad["error"]["code"], "INVALID_INPUT", "{bad}");
    let valid = bad["error"]["details"]["valid_fields"].as_array().unwrap();
    assert!(valid.contains(&json!("source")));
    assert!(!valid.contains(&json!("sources")));
}

async fn assert_source_scope(case: &Case) {
    let other = list(case, "task_list", json!({"project_id":OTHER_PROJECT})).await;
    assert_eq!(other["sources"], json!([]));
    // Keep the session enrolled and task_list available in the other project.
    let restricted = sqlx::query(
        r#"UPDATE checklist.project_grants SET capabilities='["task_get"]'
           WHERE project_id=$1 AND issuer_id=$2"#,
    )
    .bind(PROJECT)
    .bind(&case.root.issuer_id)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(restricted.rows_affected(), 1);
    let denied = list(
        case,
        "task_list",
        json!({"project_id":PROJECT,"source_provider":"fixture","fields":["source"]}),
    )
    .await;
    assert_eq!(denied["error"]["code"], "FORBIDDEN", "{denied}");
    assert!(denied.get("tasks").is_none() && denied.get("sources").is_none());
}
