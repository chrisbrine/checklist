use super::*;
use axum::http::HeaderValue;

#[test]
fn wake_context_header_is_optional_single_and_strict() {
    let mut headers = HeaderMap::new();
    assert_eq!(wake_context_requested(&headers), Ok(false));
    headers.insert(
        WAKE_CONTEXT_HEADER,
        HeaderValue::from_static(WAKE_CONTEXT_VERSION),
    );
    assert_eq!(wake_context_requested(&headers), Ok(true));
    headers.append(
        WAKE_CONTEXT_HEADER,
        HeaderValue::from_static(WAKE_CONTEXT_VERSION),
    );
    assert_eq!(
        wake_context_requested(&headers),
        Err(StatusCode::BAD_REQUEST)
    );
    for bad in ["", "0", "2", "true", " 1 "] {
        headers.insert(WAKE_CONTEXT_HEADER, HeaderValue::from_static(bad));
        assert_eq!(
            wake_context_requested(&headers),
            Err(StatusCode::BAD_REQUEST),
            "{bad:?}"
        );
    }
}

#[tokio::test]
async fn wait_for_shutdown_resolves_only_on_true_and_never_spins_on_dropped_sender() {
    let (_tx, mut dropped_rx) = watch::channel(false);
    drop(_tx);
    let dropped = tokio::time::timeout(
        Duration::from_millis(30),
        wait_for_shutdown(&mut dropped_rx),
    )
    .await;
    assert!(dropped.is_err(), "dropped false sender must stay pending");

    let (tx, mut rx) = watch::channel(false);
    let _ = tx.send(false);
    let still_open =
        tokio::time::timeout(Duration::from_millis(30), wait_for_shutdown(&mut rx)).await;
    assert!(still_open.is_err(), "false update must stay pending");

    let waiter = tokio::spawn(async move { wait_for_shutdown(&mut rx).await });
    let _ = tx.send(true);
    tokio::time::timeout(Duration::from_millis(200), waiter)
        .await
        .expect("true update must wake shutdown waiter")
        .unwrap();

    let (_tx2, mut already) = watch::channel(true);
    tokio::time::timeout(Duration::from_millis(50), wait_for_shutdown(&mut already))
        .await
        .expect("already-true receiver must resolve immediately");
}

#[test]
fn connect_error_maps_database_outages_to_503_regardless_of_host_reporting() {
    for reporting in [false, true] {
        for outage in [
            AuthError::Store(Error::Database(None)),
            AuthError::Store(Error::Fenced),
            AuthError::Store(Error::ContinuityUnproved),
            AuthError::Store(Error::Migration(None)),
        ] {
            assert_eq!(
                connect_error(reporting, outage),
                StatusCode::SERVICE_UNAVAILABLE,
                "reporting={reporting}"
            );
        }
        assert_eq!(
            connect_error(reporting, AuthError::Unauthenticated),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            connect_error(reporting, AuthError::Store(Error::Conflict)),
            StatusCode::CONFLICT
        );
        assert_eq!(
            connect_error(reporting, AuthError::Store(Error::InvalidInput)),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        connect_error(false, AuthError::Store(Error::Unauthorized)),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        connect_error(true, AuthError::Store(Error::Unauthorized)),
        StatusCode::FORBIDDEN
    );
}
