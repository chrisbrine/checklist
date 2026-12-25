use super::*;

#[test]
fn file_scope_catalog_and_validation_use_path_access_objects() {
    let tool = find_tool("work_claim").unwrap();
    let definition = tool.definition();
    let fields = &definition["inputSchema"]["properties"]["file_scopes"]["items"];
    assert_eq!(fields["required"], json!(["path", "access"]));
    assert_eq!(
        fields["properties"]["access"]["enum"],
        json!(["read", "write"])
    );

    let files = json!({"file_scopes":[{"path":"src/lib.rs","access":"write"}]});
    assert!(check_tool_arguments(tool, &files).is_ok());
    let legacy =
        json!({"file_scopes":[{"root_id":"primary","path":"src/lib.rs","access":"write"}]});
    assert!(check_tool_arguments(tool, &legacy).is_ok());
}
