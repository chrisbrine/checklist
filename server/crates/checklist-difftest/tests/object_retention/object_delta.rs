//! CL-697 seal-object-delta against a real capture, Garage and the encrypted backup root.
use super::*;
use checklist_object_delta::{DeltaRequest, seal_object_delta};
use serde_json::Value;

const DELTA_TICKET: &str = "object-delta";

async fn delta(g: &Gear, base: Uuid, prior: Vec<(Uuid, [u8; 32])>) -> Result<Value, Error> {
    let request = DeltaRequest { base, prior };
    seal_object_delta(&g.f.pool, &g.managed, &g.recovery, &request).await
}

fn pinned(receipt: &Value) -> (Uuid, [u8; 32]) {
    let text = receipt["manifest"]["sha256"].as_str().unwrap();
    let mut digest = [0u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap();
    }
    (receipt["delta"].as_str().unwrap().parse().unwrap(), digest)
}

async fn sealed_plaintext(g: &Gear, receipt: &Value) -> Vec<u8> {
    let locator = g
        .recovery
        .locator(receipt["sealed"][0]["key"].as_str().unwrap())
        .unwrap();
    let mut plain = Vec::new();
    let mut file = g.recovery.open_backup_file(&locator).await.unwrap();
    file.read_to_end(&mut plain).await.unwrap();
    plain
}

pub(crate) async fn object_delta() {
    let g = Gear::new().await;
    ticket(&g.f.pool, DELTA_TICKET, 300).await;
    g.object(DELTA_TICKET, b"captured in the base generation")
        .await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (base, lease, run) = backup_start(&g, &service).await;
    g.capture.begin(base).await.unwrap();
    backup_finish(&g, base, &lease, &run, 1).await;
    let d1 = deltas_cover_exactly_what_is_new(&g, base).await;
    earlier_deltas_and_bases_must_be_exact(&g, base, &d1).await;
}

async fn deltas_cover_exactly_what_is_new(g: &Gear, base: Uuid) -> Value {
    let empty = delta(g, base, vec![]).await.unwrap();
    assert_eq!(empty["objects"], 0, "the base covers every live object");
    let (first, _) = g.object(DELTA_TICKET, b"written after the base").await;
    let d1 = delta(g, base, vec![]).await.unwrap();
    assert_eq!(d1["objects"], 1);
    assert_eq!(d1["sealed"][0]["id"], first.to_string());
    assert_eq!(sealed_plaintext(g, &d1).await, b"written after the base");
    let (second, _) = g.object(DELTA_TICKET, b"written inside the fence").await;
    let d2 = delta(g, base, vec![pinned(&d1)]).await.unwrap();
    assert_eq!(d2["objects"], 1, "D2 seals only what the base and D1 miss");
    assert_eq!(d2["sealed"][0]["id"], second.to_string());
    let both = delta(g, base, vec![pinned(&d1), pinned(&d2)])
        .await
        .unwrap();
    assert_eq!(both["objects"], 0);
    println!(
        "seal-object-delta: D1 {} s, D2 {} s",
        d1["seconds"], d2["seconds"]
    );
    d1
}

async fn earlier_deltas_and_bases_must_be_exact(g: &Gear, base: Uuid, d1: &Value) {
    let (d1_id, _) = pinned(d1);
    let altered = delta(g, base, vec![(d1_id, [0; 32])]).await;
    assert!(
        matches!(altered, Err(Error::Changed)),
        "a prior manifest at another digest"
    );
    let unverified = delta(g, Uuid::new_v4(), vec![]).await;
    assert!(
        matches!(unverified, Err(Error::Missing)),
        "a base that is not a verified generation"
    );
}
