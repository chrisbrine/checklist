use super::*;

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: PostgreSQL and assembled HTTPS"
)]
async fn disabled_assistant_resolution_never_returns_a_routing_target() {
    let server = Assembly::start().await;
    let caps = ["agent_resolve", "message_send"];
    let (key, machine) = server.machine(&caps).await;
    let caller = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "disabled-resolution", &caps),
        )
        .await;
    assert!(
        direct_catalog(&server, &caller.access_token)
            .await
            .contains_key("agent_resolve")
    );
    for (selector, target) in [("name", "Synthetic"), ("agent_profile_id", "synthetic")] {
        let mut args = json!({"project_id":PROJECT, (selector):target});
        let reply = catalog_tool(&server, &caller, "agent_resolve", args.clone()).await;
        let data = &reply["result"]["structuredContent"];
        assert_eq!(data["state"], "not_found");
        assert_eq!(data["candidates"], json!([]));
        assert!(data.get("recipient_target").is_none());
        let path = "/v1/queries/agent_resolve";
        let (_, http) = json_response(
            server.get_query(
                path,
                &caller,
                &[("project_id", PROJECT), (selector, target)],
            ),
            StatusCode::OK,
        )
        .await;
        assert_eq!(&http["data"], data);
        json_response(
            server.get_query(
                path,
                &caller,
                &[("project_id", OTHER_PROJECT), (selector, target)],
            ),
            StatusCode::FORBIDDEN,
        )
        .await;
        args["project_id"] = json!(OTHER_PROJECT);
        assert_assembled_refusal(
            &server,
            &caller.access_token,
            "agent_resolve",
            args,
            "FORBIDDEN",
        )
        .await;
    }
}
