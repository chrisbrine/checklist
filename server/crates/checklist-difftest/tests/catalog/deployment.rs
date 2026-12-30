#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled production route manifest"
)]
async fn deployment_manifest_matches_the_public_listener_and_keeps_private_paths_closed() {
    let server = Assembly::start().await;
    let routes = checklist_api_registry::registry::deployment_routes()
        .expect("unique deployment method and path pairs");
    assert_deployment_manifest(&routes);
    assert_public_listener_matches_manifest(&server, routes).await;
}

fn assert_deployment_manifest(routes: &[checklist_api_registry::registry::Route]) {
    use checklist_api_registry::registry::Access;

    assert!(
        routes
            .windows(2)
            .all(|window| (window[0].method, window[0].path.as_str())
                < (window[1].method, window[1].path.as_str()))
    );
    let by_access = |access: Access| -> Vec<_> {
        routes
            .iter()
            .filter(|route| route.access == access)
            .map(|route| (route.method, route.path.as_str()))
            .collect()
    };
    assert_eq!(
        by_access(Access::Operator),
        [
            ("GET", "/health/ready"),
            ("GET", "/metrics"),
            ("GET", "/readyz"),
        ]
    );
    assert_eq!(
        by_access(Access::ShimPrivate),
        [
            ("GET", "/v1/host/hooks/codex/pickup"),
            ("POST", "/v1/host/hooks/codex/confirm"),
        ]
    );
    let client = by_access(Access::Client);
    for path in [
        "/v1/auth/owner/reauth/challenge",
        "/v1/auth/owner/reauth/finish",
    ] {
        assert_eq!(
            client
                .iter()
                .filter(|(_, candidate)| *candidate == path)
                .copied()
                .collect::<Vec<_>>(),
            [("POST", path)]
        );
    }
}

async fn assert_public_listener_matches_manifest(
    server: &Assembly,
    routes: Vec<checklist_api_registry::registry::Route>,
) {
    use checklist_api_registry::registry::Access;

    for route in routes {
        let path = concrete_route(&route.path);
        let reply =
            send(server.request(Method::from_bytes(route.method.as_bytes()).unwrap(), &path)).await;
        let status = reply.status();
        match route.access {
            Access::Client => assert!(
                !matches!(
                    status,
                    StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
                ) || matches!(
                    (route.method, route.path.as_str()),
                    ("GET" | "DELETE", "/mcp")
                ),
                "{} {} returned {status}",
                route.method,
                route.path,
            ),
            Access::Operator | Access::ShimPrivate => assert!(
                matches!(
                    status,
                    StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
                ),
                "{} {} exposed through the public origin",
                route.method,
                route.path,
            ),
        }
    }
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled reauthentication"
)]
async fn owner_reauth_challenge_issue_is_durably_bounded_and_recovery_still_works() {
    let server = Assembly::start().await;
    let envelope = issue_bounded_reauth_challenge(&server).await;
    assert_reauth_recovers_owner(&server, envelope).await;
    assert_expired_reauth_challenges_are_replaced(&server).await;
}

async fn issue_bounded_reauth_challenge(server: &Assembly) -> checklist_domain::identity::Envelope {
    let replies =
        futures_util::future::join_all((0..8).map(|_| send(owner_reauth_challenge(server)))).await;
    let mut issued = std::collections::BTreeSet::new();
    for reply in replies {
        let (_, reply) = assembly::response_json(reply, StatusCode::OK).await;
        let envelope: checklist_domain::identity::Envelope =
            serde_json::from_value(reply["data"].clone()).unwrap();
        issued.insert(envelope.challenge_id);
    }
    assert_eq!(issued.len(), 4);
    assert_eq!(count_owner_reauth_challenges(server).await, (4, 4));
    let (headers, reply) = json_response(owner_reauth_challenge(server), StatusCode::OK).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(count_owner_reauth_challenges(server).await, (4, 4));
    let envelope: checklist_domain::identity::Envelope =
        serde_json::from_value(reply["data"].clone()).unwrap();
    assert!(issued.contains(&envelope.challenge_id));
    envelope
}

fn owner_reauth_challenge(server: &Assembly) -> RequestBuilder {
    let issuer = &server.db.owner.issuer_id;
    server
        .request(Method::POST, "/v1/auth/owner/reauth/challenge")
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({"issuer_id":issuer}).to_string())
}

async fn count_owner_reauth_challenges(server: &Assembly) -> (i64, i64) {
    let issuer = &server.db.owner.issuer_id;
    sqlx::query_as::<_, (i64, i64)>("SELECT count(*),count(b.challenge_id)
            FROM checklist.auth_challenges c LEFT JOIN checklist.identity_challenge_bindings b ON b.challenge_id=c.id
            WHERE c.issuer_id=$1 AND c.purpose='owner_reauth'")
            .bind(issuer).fetch_one(&server.db.pool)
        .await
        .unwrap()
}

async fn assert_reauth_recovers_owner(
    server: &Assembly,
    mut envelope: checklist_domain::identity::Envelope,
) {
    let issuer = &server.db.owner.issuer_id;
    envelope.command_id = uuid::Uuid::new_v4();
    let finish = |key: &Key| {
        server
            .request(Method::POST, "/v1/auth/owner/reauth/finish")
            .header(header::CONTENT_TYPE, "application/json")
            .body(
                json!({"issuer_id":issuer,"challenge_id":envelope.challenge_id,
                    "command_id":envelope.command_id,"signature":key.wire_signature(&envelope),
                })
                .to_string(),
            )
    };
    assert_eq!(
        send(finish(&Key::new())).await.status(),
        StatusCode::FORBIDDEN
    );
    let (headers, current) = json_response(finish(&server.db.owner_key), StatusCode::OK).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let recovered = current["data"]["access_token"].as_str().unwrap();
    json_response(
        server
            .request(Method::GET, "/v1/projects")
            .bearer_auth(recovered),
        StatusCode::OK,
    )
    .await;
    assert!(
        !send(finish(&server.db.owner_key))
            .await
            .status()
            .is_success()
    );
}

async fn assert_expired_reauth_challenges_are_replaced(server: &Assembly) {
    let issuer = &server.db.owner.issuer_id;
    assert_eq!(count_owner_reauth_challenges(server).await, (4, 4));
    sqlx::query(
        "UPDATE checklist.auth_challenges SET expires_at=clock_timestamp()-interval '1 second'
         WHERE issuer_id=$1 AND purpose='owner_reauth'",
    )
    .bind(issuer)
    .execute(&server.db.pool)
    .await
    .unwrap();
    json_response(owner_reauth_challenge(server), StatusCode::OK).await;
    assert_eq!(count_owner_reauth_challenges(server).await, (1, 1));
}

fn concrete_route(template: &str) -> String {
    let fixture_id = "7cf9246d-b6b6-489a-adc7-3f34b667f3ef";
    let selector = checklist_domain::browser_selector::encode(PROJECT).unwrap();
    let mut segments = Vec::new();
    for segment in template.split('/') {
        let value = match segment {
            "{project_id}" => PROJECT,
            "{p}" => &selector,
            "{page}" | "{part}" | "{ordinal}" => "1",
            value if value.starts_with('{') && value.ends_with('}') => fixture_id,
            value => value,
        };
        segments.push(value);
    }
    segments.join("/")
}
