use super::{
    AUTHORING, Assembly, CAPS, Credentials, OTHER_PROJECT, PROJECT, adopt_type, binding,
    create_round, create_type, failure, id, json_response, queued_owner_data, seed_project, send,
    step,
};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};

pub(super) async fn run() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let fixture: Value = serde_json::from_str(AUTHORING).unwrap();
    let swift = crate::assembly::reference::paired("3Ga");
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "media-authoring", CAPS))
        .await;

    let draft = create_type(&server, &fixture).await;
    let type_id = id(&draft);
    let headers = assert_worker_projection(&server, &fixture, &worker, &draft).await;
    assert_immutable_candidate(&server, &fixture, swift.as_ref(), type_id).await;
    let foreign = send(
        server
            .get_query(
                "/v1/queries/media_type_get",
                &server.db.owner,
                &[("project_id", OTHER_PROJECT), ("type_id", type_id)],
            )
            .header(header::IF_NONE_MATCH, &headers[header::ETAG]),
    )
    .await;
    failure(foreign, &step(&fixture, "foreign-type")["code"]).await;
}

async fn assert_worker_projection(
    server: &Assembly,
    fixture: &Value,
    worker: &Credentials,
    draft: &Value,
) -> header::HeaderMap {
    let type_id = id(draft);
    let scoped_query = || {
        server.get_query(
            "/v1/queries/media_type_get",
            worker,
            &[("project_id", PROJECT), ("type_id", type_id)],
        )
    };
    let refusal = send(scoped_query()).await;
    failure(refusal, &step(fixture, "draft-hidden")["code"]).await;
    let adopted = adopt_type(server, draft).await;
    assert_eq!(adopted["adopted_revision_id"], draft["draft_revision_id"]);
    let (headers, safe) = json_response(scoped_query(), StatusCode::OK).await;
    assert_eq!(safe["data"]["type_revision_id"], draft["draft_revision_id"]);
    for omitted in [
        "adoptions",
        "author",
        "record_references",
        "observed_type_token",
        "draft_revision",
    ] {
        assert!(
            safe["data"].get(omitted).is_none(),
            "worker leaked {omitted}"
        );
    }
    let unchanged =
        send(scoped_query().header(header::IF_NONE_MATCH, &headers[header::ETAG])).await;
    assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);

    headers
}

async fn assert_immutable_candidate(
    server: &Assembly,
    fixture: &Value,
    swift: Option<&Value>,
    type_id: &str,
) {
    let round = create_round(server, type_id, "Synthetic exact-media round").await;
    let mut args = step(fixture, "initial-item")["params"].clone();
    args["round_id"] = json!(id(&round));
    let item = queued_owner_data(server, "media_item_create", &args).await;
    let (_, readback) = json_response(
        server.get_query(
            "/v1/queries/media_item_get",
            &server.db.owner,
            &[
                ("project_id", PROJECT),
                ("round_id", id(&round)),
                ("item_id", id(&item)),
            ],
        ),
        StatusCode::OK,
    )
    .await;
    let candidate = &readback["data"]["candidates"][0]["slots"][0];
    let paired = match swift {
        Some(observed) => &observed["candidate-exact"]["check"],
        None => &step(fixture, "candidate-exact")["expect"],
    };
    assert_eq!(candidate["sha256"], paired["candidates.0.slots.0.sha256"]);
    assert_eq!(candidate["text"], paired["candidates.0.slots.0.text"]);
    assert_eq!(
        candidate["encoding"],
        paired["candidates.0.slots.0.encoding"]
    );
}
