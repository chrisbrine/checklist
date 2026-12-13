use super::*;

pub(crate) async fn check() {
    let server = Server::start().await;
    let project = server
        .invoke(
            "project_create",
            &json!({"name":"Taxonomy","key_prefix":"TX"}),
        )
        .await;
    let p = &project["data"]["id"];
    let status = server
        .invoke(
            "status_create",
            &json!({"project_id":p,"name":"Custom","category":"parked"}),
        )
        .await;
    let edited = server
        .invoke(
            "status_edit",
            &json!({"project_id":p,"status_id":status["data"]["id"],
        "expected_revision":1,"category":"blocked"}),
        )
        .await;
    assert_eq!(edited["data"]["category"], "blocked", "{edited}");
    let historical = server
        .invoke("taxonomy_get", &json!({"project_id":p,"revision":2}))
        .await;
    let current = server
        .invoke("taxonomy_get", &json!({"project_id":p}))
        .await;
    for (snapshot, category) in [
        (&historical["data"], "parked"),
        (&current["data"], "blocked"),
    ] {
        assert_eq!(snapshot["preset"], "production");
        assert_eq!(snapshot["guards"]["category_change"], "unused_only");
        assert_eq!(row(snapshot, "Custom")["category"], category);
    }
    let done = row(&current["data"], "Done");
    let refused = server
        .invoke(
            "status_edit",
            &json!({"project_id":p,"status_id":done["id"],
        "expected_revision":done["revision"],"category":"parked"}),
        )
        .await;
    assert_eq!(refused["error"]["code"], "STATUS_REQUIRED", "{refused}");
}

fn row<'a>(snapshot: &'a Value, name: &str) -> &'a Value {
    snapshot["statuses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap()
}
