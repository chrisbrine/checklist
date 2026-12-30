use super::*;
use checklist_domain::identity::encode_secret;

fn arena(capacity: usize) -> (Extensions, Arc<Semaphore>) {
    let semaphore = Arc::new(Semaphore::new(capacity));
    let mut ext = Extensions::new();
    ext.insert(semaphore.clone());
    ext.insert(QueryReserve(|ext, bytes| {
        ext.get::<Arc<Semaphore>>()?
            .clone()
            .try_acquire_many_owned(bytes.try_into().ok()?)
            .ok()
    }));
    (ext, semaphore)
}

#[test]
fn query_arena_reserves_before_parse_and_releases_invalid_json() {
    let bytes = br#"{"field":}"#;
    let charge = decoded_json_charge(bytes, QUERY_JSON_CHARGE).unwrap();
    let (ext, _) = arena(charge - 1);
    assert_eq!(QueryJson::new(&ext).decode(bytes), Err(QueryError::Busy));
    let (ext, ledger) = arena(charge);
    assert!(QueryJson::new(&ext).decode(bytes).is_err());
    assert_eq!(ledger.available_permits(), charge);
}

#[test]
fn query_arena_holds_every_field_until_the_query_drops() {
    let raw = br#"{"examples":{}}"#;
    let wire = encode_secret(raw);
    let charge = decoded_json_charge(raw, QUERY_JSON_CHARGE).unwrap();
    let capacity = 2 * charge + wire.len();
    let (ext, ledger) = arena(capacity);
    let mut decoder = QueryJson::new(&ext);
    decoder.compound(&wire).unwrap();
    assert_eq!(ledger.available_permits(), capacity - charge);
    decoder.decode(raw).unwrap();
    assert_eq!(ledger.available_permits(), wire.len());
    assert_eq!(decoder.decode(raw), Err(QueryError::Busy));
    drop(decoder);
    assert_eq!(ledger.available_permits(), capacity);
}

#[tokio::test]
async fn query_arena_releases_when_the_handler_is_cancelled() {
    let (ext, ledger) = arena(4096);
    let (send, ready) = tokio::sync::oneshot::channel();
    let request = tokio::spawn(wait_with_query(ext, send));
    ready.await.unwrap();
    assert!(ledger.available_permits() < 4096);
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert_eq!(ledger.available_permits(), 4096);
}

async fn wait_with_query(ext: Extensions, ready: tokio::sync::oneshot::Sender<()>) {
    let mut decoder = QueryJson::new(&ext);
    let _args = decoder.decode(br#"{"filter":{}}"#).unwrap();
    ready.send(()).unwrap();
    std::future::pending::<()>().await;
}
