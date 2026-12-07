use super::*;
mod family_pages;
use crate::backend::{BucketNames, Maintenance, MaintenanceEndpoint};
use crate::versions::missing::Family;
use serde_json::json;
use std::{future::pending, task::Poll};
use uuid::Uuid;

#[tokio::test]
async fn missing_census_refuses_excess_calls_and_releases_slot_on_cancel() {
    let wait = || run_census(pending::<Result<(), Error>>());
    let mut first = Box::pin(wait());
    let mut second = Box::pin(wait());
    std::future::poll_fn(|cx| {
        assert!(first.as_mut().poll(cx).is_pending());
        assert!(second.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    assert!(matches!(
        run_census(async { Ok::<_, Error>(()) }).await,
        Err(Error::Rule("OBJECT_WORK_BUSY"))
    ));
    drop(first);
    run_census(async { Ok::<_, Error>(()) }).await.unwrap();
}

#[tokio::test]
async fn missing_census_advances_over_sparse_rows_for_both_routes() {
    let objects = empty_objects(1);
    let authority = Authority {
        principal: "synthetic".into(),
        issuer_generation: 1,
        grant_generation: 1,
        epoch: 1,
        incarnation: Uuid::new_v4(),
    };
    let issuer = Issuer {
        id: "synthetic",
        owner: true,
        capability: "census",
        write: false,
    };
    let token_key = [3; 32];
    for key in [None, Some(&token_key)] {
        verify_sparse_page(&objects, (&authority, &issuer), key).await;
    }
}

#[tokio::test]
async fn missing_original_census_keeps_the_second_absence_after_a_limit_of_one() {
    let objects = empty_objects(1);
    let authority = Authority {
        principal: "synthetic".into(),
        issuer_generation: 1,
        grant_generation: 1,
        epoch: 1,
        incarnation: Uuid::new_v4(),
    };
    let issuer = Issuer {
        id: "synthetic",
        owner: true,
        capability: "census",
        write: false,
    };
    let make =
        |after| Census::new("synthetic", (&authority, &issuer), (1, false, after), None).unwrap();
    let (issues, after, examined) = make(None)
        .inspect(settled_originals(&["first", "second"]), &objects)
        .await
        .unwrap();
    assert_eq!(issues[0]["record_id"], "first");
    assert_eq!(issues[0]["state"], "settled");
    assert_eq!((after.as_deref(), examined), (Some("first"), 1));
    let census = make(after.as_deref());
    assert_eq!(census.start().id, "first");
    let (issues, after, examined) = census
        .inspect(settled_originals(&["second"]), &objects)
        .await
        .unwrap();
    assert_eq!(issues[0]["record_id"], "second");
    assert_eq!(issues[0]["state"], "settled");
    assert_eq!((after, examined), (None, 1));
}

fn settled_originals(ids: &[&str]) -> InventoryPage {
    let rows = ids.iter().map(|id| {
        let loss = json!({"found_at":"2026-12-04T00:00:00Z","last_known_sha256":"fixture","last_known_size":1});
        let record = Requirement::decode(json!({
            "family":Family::AttachmentOriginal,"record_id":id,"revision":1,
            "sha256":"fixture","size":1,"original_loss":loss,
        })).unwrap();
        (Seek { id: (*id).into(), ..Seek::default() }, Some(record))
    }).collect();
    InventoryPage { rows, more: false }
}

#[tokio::test]
async fn missing_census_stops_slow_checks_and_resumes_after_completed_rows() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let objects = empty_objects(listener.local_addr().unwrap().port());
    let authority = Authority {
        principal: "synthetic".into(),
        issuer_generation: 1,
        grant_generation: 1,
        epoch: 1,
        incarnation: Uuid::new_v4(),
    };
    let issuer = Issuer {
        id: "synthetic",
        owner: true,
        capability: "census",
        write: false,
    };
    let make =
        |after| Census::new("synthetic", (&authority, &issuer), (48, false, after), None).unwrap();
    let before = Instant::now();
    let (issues, next, examined) = make(None)
        .inspect(slow_inventory(), &objects)
        .await
        .unwrap();
    assert!(before.elapsed() < Duration::from_secs(5));
    assert!(!issues.is_empty() && issues.len() < 48);
    assert_eq!(examined, issues.len());
    assert!(issues.iter().all(|issue| issue["state"] == "uncheckable"));
    assert_eq!(
        issues.last().unwrap()["record_id"].as_str(),
        next.as_deref()
    );
    assert_eq!(make(next.as_deref()).start().id, next.unwrap());
}

fn slow_inventory() -> InventoryPage {
    let rows = (0..48).map(|index| {
        let id = format!("attachment-{index:02}");
        let target = Requirement::decode(json!({
            "family":Family::AttachmentOriginal,"record_id":id,"revision":1,
            "bucket":"synthetic-managed","relative_path":format!("projects/synthetic/shared/icon/{id}/v1/raw")
        })).unwrap();
        (Seek { id, ..Seek::default() }, Some(target))
    }).collect();
    InventoryPage { rows, more: true }
}

async fn verify_sparse_page(
    objects: &Objects,
    authority: (&Authority, &Issuer<'_>),
    key: Option<&[u8; 32]>,
) {
    let scope = Census::new("synthetic", authority, (1, false, None), key).unwrap();
    let first = Seek {
        id: "first".into(),
        ..Seek::default()
    };
    let second = Seek {
        id: "second".into(),
        ..Seek::default()
    };
    let (items, after, examined) = scope
        .inspect(
            InventoryPage {
                rows: vec![(first, None)],
                more: true,
            },
            objects,
        )
        .await
        .unwrap();
    assert!(items.is_empty());
    assert_eq!(examined, 1);
    let scope = Census::new("synthetic", authority, (1, false, after.as_deref()), key).unwrap();
    assert_eq!(scope.start().id, "first");
    let issue = Requirement::decode(
        json!({"family":Family::AttachmentOriginal,"record_id":"second",
        "revision":1}),
    )
    .unwrap();
    let (items, after, examined) = scope
        .inspect(
            InventoryPage {
                rows: vec![(second, Some(issue))],
                more: false,
            },
            objects,
        )
        .await
        .unwrap();
    assert_eq!(items[0]["state"], "uncheckable");
    assert_eq!(examined, 1);
    assert!(after.is_none());
}

fn empty_objects(port: u16) -> Objects {
    let buckets = BucketNames::new("synthetic-managed", "synthetic-exports").unwrap();
    let pool = sqlx::PgPool::connect_lazy("postgresql://fixture@127.0.0.1:1/unused").unwrap();
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: &format!("http://127.0.0.1:{port}"),
            region: "fixture",
            key: "fixture",
            secret: "fixture",
            ca: None,
        },
        buckets.clone(),
        pool,
    )
    .unwrap();
    Objects::new(buckets, maintenance, None)
}
