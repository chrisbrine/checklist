use super::*;
use tokio::runtime::Builder;

fn block_on<T>(future: impl Future<Output = T>) -> T {
    Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn status(code: u16) -> reqwest::StatusCode {
    reqwest::StatusCode::from_u16(code).unwrap()
}

struct RacingStream {
    rotate_on_error: Option<watch::Sender<u64>>,
    error: Option<Error>,
}

impl HintStream for RacingStream {
    async fn next(&mut self) -> Result<Option<HintFrame>, Error> {
        if let Some(tx) = self.rotate_on_error.take() {
            let _ = tx.send(1);
        }
        Err(self.error.take().unwrap_or(Error::Network))
    }
}

#[test]
fn disconnect_racing_with_local_rotation_renews_cleanly_while_other_errors_surface() {
    let (tx0, rx0) = watch::channel(0u64);
    let _ = tx0.send(1);
    assert!(rotated_disconnect(&Error::Network, &rx0, 0));
    assert!(rotated_disconnect(&Error::Http(status(401)), &rx0, 0));
    assert!(!rotated_disconnect(&Error::Http(status(409)), &rx0, 0));
    assert!(!rotated_disconnect(&Error::Http(status(503)), &rx0, 0));
    assert!(!rotated_disconnect(&Error::Protocol("bad frame"), &rx0, 0));
    let (_tx1, rx1) = watch::channel(1u64);
    assert!(!rotated_disconnect(&Error::Network, &rx1, 1));

    for error in [Error::Network, Error::Http(status(401))] {
        let (tx, mut rx) = watch::channel(0u64);
        let mut stream = RacingStream {
            rotate_on_error: Some(tx),
            error: Some(error),
        };
        let next = block_on(next_or_renew(&mut stream, None, Some(&mut rx)));
        assert!(matches!(next, Ok(NextFrame::Renew)));
    }

    let (tx, mut rx) = watch::channel(0u64);
    let mut protocol_stream = RacingStream {
        rotate_on_error: Some(tx),
        error: Some(Error::Protocol("bad frame")),
    };
    let proto = block_on(next_or_renew(&mut protocol_stream, None, Some(&mut rx)));
    assert!(matches!(proto, Err(Error::Protocol("bad frame"))));

    let (_tx, mut rx_idle) = watch::channel(0u64);
    let mut network_stream = RacingStream {
        rotate_on_error: None,
        error: Some(Error::Network),
    };
    let net = block_on(next_or_renew(&mut network_stream, None, Some(&mut rx_idle)));
    assert!(matches!(net, Err(Error::Network)));
}
