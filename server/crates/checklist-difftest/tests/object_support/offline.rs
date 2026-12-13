//! An object service whose signer presigns offline. No object server answers,
//! so only database paths and signed transfer handles can be checked.

use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    versions::Objects,
};
use sqlx::PgPool;

pub(crate) fn offline_objects(pool: &PgPool) -> Objects {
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
        pool.clone(),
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
    Objects::new(buckets, maintenance, Some(signer))
}
