use super::*;
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    reads::Read,
    versions::{Issuer, Objects},
};

pub(super) async fn assert_lease(fixture: &Fixture, prior: &Value) {
    let buckets = BucketNames::new("managed", "exports").unwrap();
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: "http://127.0.0.1:1",
            region: "fixture",
            key: "fixture",
            secret: "fixture",
            ca: None,
        },
        buckets.clone(),
        fixture.pool.clone(),
    )
    .unwrap();
    let signer = Signer::new(
        "https://edge.example",
        "fixture",
        "fixture",
        "fixture",
        buckets.clone(),
    )
    .unwrap();
    let objects = std::sync::Arc::new(Objects::new(buckets, maintenance, Some(signer)));
    let revision = verify_metadata_revision(fixture, objects.clone(), prior).await;
    let issuer = Issuer {
        id: crate::identity_fixture::OWNER_ID,
        owner: true,
        capability: "attachment_read",
        write: false,
    };
    let mut args = Read {
        expected_revision: Some(revision),
        object_version: prior["object_version"].as_i64(),
        ..Read::original(prior["attachment_id"].as_str().unwrap().to_owned())
    };
    let mut db = fixture.pool.begin().await.unwrap();
    let lease = objects
        .lease(&mut db, PROJECT, &issuer, &args)
        .await
        .unwrap();
    assert_eq!(lease.object_id.to_string(), ORIGINAL);
    assert_eq!(lease.object_version, 1);
    assert_eq!(lease.sha256, prior["sha256"]);
    args.expected_revision = Some(revision + 1);
    assert!(matches!(
        objects.lease(&mut db, PROJECT, &issuer, &args).await,
        Err(checklist_object_operations::versions::Error::Conflict)
    ));
    args.expected_revision = Some(revision);
    assert!(
        objects
            .lease(&mut db, OTHER_PROJECT, &issuer, &args)
            .await
            .is_err()
    );
    db.rollback().await.unwrap();
}

async fn verify_metadata_revision(
    fixture: &Fixture,
    objects: std::sync::Arc<Objects>,
    prior: &Value,
) -> i64 {
    let routes = checklist_api::object_routes::ObjectCommands::new(
        fixture.service.clone(),
        fixture.pool.clone(),
        objects,
    );
    let read = |args| routes.attachment_metadata(&fixture.owner.access_token, PROJECT, args);
    let input = json!({"attachment_id":prior["attachment_id"]});
    let metadata = read(input.clone()).await.unwrap();
    let revision = metadata["data"]["revision"].as_i64().unwrap();
    let mut input = input;
    input["expected_revision"] = json!(revision);
    assert_eq!(read(input.clone()).await.unwrap(), metadata);
    input["expected_revision"] = json!(revision + 1);
    assert!(read(input).await.is_err());
    revision
}
