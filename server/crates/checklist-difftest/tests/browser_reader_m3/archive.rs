use super::{Browser, Fixture, PROJECT, StatusCode, media_reader, net::Http, objects, roles, wire};
use serde_json::Value;

pub(super) async fn check(
    f: &Fixture,
    http: &Http,
    origin: &objects::BytesFixture,
    edge: &objects::EdgeFixture,
    selector: &Value,
) {
    let reader = media_reader(f).await;
    let browser = Browser {
        http,
        reader: &reader,
    };
    let lease = browser.lease(wire::ATTACHMENT, selector.to_owned()).await;
    let resume = origin.pause_next_body().await;
    let mut admitted = edge.read(&lease).send().await.unwrap();
    assert_eq!(admitted.status(), StatusCode::OK);
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
    resume.send(()).unwrap();
    assert!(
        admitted.chunk().await.is_err(),
        "per-send check must refuse the archived project"
    );
    roles::binding_refused(edge, &lease).await;
}
