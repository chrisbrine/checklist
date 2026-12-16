//! CL-708: the server closes an idle keep-alive connection 3 s after its last
//! response. A request that meets that close on a pooled connection must not
//! reach the caller as a network failure when it is safe to send again.

use super::*;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

/// What the fixture saw: the connection number and the request path.
type Seen = (usize, String);

/// Serve keep-alive replies. On the first connection, reply to `served`
/// requests and then read one more and close without a reply, as the server
/// does when its idle close meets an arriving request. Later connections reply
/// to every request until the client closes them.
async fn closing_server(listener: TcpListener, served: usize, seen: mpsc::UnboundedSender<Seen>) {
    for connection in 1.. {
        let Ok((socket, _)) = listener.accept().await else {
            return;
        };
        let close_after = (connection == 1).then_some(served);
        tokio::spawn(serve_connection(
            socket,
            connection,
            close_after,
            seen.clone(),
        ));
    }
}

async fn serve_connection(
    socket: TcpStream,
    connection: usize,
    close_after: Option<usize>,
    seen: mpsc::UnboundedSender<Seen>,
) {
    let mut stream = BufReader::new(socket);
    for count in 0.. {
        let Some(path) = read_request(&mut stream).await else {
            return;
        };
        seen.send((connection, path)).unwrap();
        if close_after == Some(count) {
            return;
        }
        let ok = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
        stream.get_mut().write_all(ok).await.unwrap();
    }
}

async fn read_request(stream: &mut BufReader<TcpStream>) -> Option<String> {
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if stream.read_line(&mut head).await.ok()? == 0 {
            return None;
        }
    }
    let length: usize = head
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length: ")
                .map(str::to_owned)
        })
        .map_or(0, |length| length.parse().unwrap());
    stream.read_exact(&mut vec![0; length]).await.ok()?;
    Some(head.split_ascii_whitespace().nth(1)?.to_owned())
}

async fn fixture(served: usize) -> (String, mpsc::UnboundedReceiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (seen, log) = mpsc::unbounded_channel();
    tokio::spawn(closing_server(listener, served, seen));
    (origin, log)
}

fn pooled() -> Client {
    server_client(&Trust::Platform, false, Some(Duration::from_secs(5))).unwrap()
}

fn drain(log: &mut mpsc::UnboundedReceiver<Seen>) -> Vec<Seen> {
    std::iter::from_fn(|| log.try_recv().ok()).collect()
}

async fn assert_ok(client: &Client, url: &str) {
    let reply = send(client.post(url)).await.unwrap();
    assert_eq!(read_json(reply).await.unwrap(), json!({"ok": true}));
}

#[tokio::test]
async fn repeatable_mints_retry_once_after_the_server_closes_a_pooled_connection() {
    for path in REPEATABLE_MINTS {
        let (origin, mut log) = fixture(1).await;
        let (client, url) = (pooled(), format!("{origin}{path}"));
        assert_ok(&client, &url).await;
        assert_ok(&client, &url).await;
        let path = path.to_owned();
        // The second request reused connection 1, met its close, and was sent
        // once more on a new connection.
        let expected = vec![(1, path.clone()), (1, path.clone()), (2, path)];
        assert_eq!(drain(&mut log), expected);
    }
}

#[tokio::test]
async fn a_refresh_finish_is_never_resent_and_single_use_never_reuses_a_connection() {
    let refresh = "/v1/auth/token/refresh";
    let (origin, mut log) = fixture(1).await;
    let client = pooled();
    send(client.post(format!("{origin}/v1/auth/token/challenge")))
        .await
        .unwrap();
    let stale = send(client.post(format!("{origin}{refresh}"))).await;
    assert_eq!(stale.unwrap_err(), Error::Network);
    let challenge = "/v1/auth/token/challenge".to_owned();
    assert_eq!(
        drain(&mut log),
        vec![(1, challenge), (1, refresh.to_owned())]
    );

    let (origin, mut log) = fixture(usize::MAX).await;
    let single = single_use_client(&Trust::Platform, false).unwrap();
    assert_ok(&single, &format!("{origin}{refresh}")).await;
    assert_ok(&single, &format!("{origin}{refresh}")).await;
    assert_eq!(
        drain(&mut log),
        vec![(1, refresh.to_owned()), (2, refresh.to_owned())]
    );
}

/// `checklist-server` closes an idle keep-alive connection after this long.
const SERVER_IDLE_CLOSE: Duration = Duration::from_secs(3);

#[tokio::test]
async fn the_pool_drops_a_connection_well_before_the_server_closes_it() {
    let (origin, mut log) = fixture(usize::MAX).await;
    let client = pooled();
    let path = "/v1/command-admissions";
    send(client.post(format!("{origin}{path}"))).await.unwrap();
    // This fixture keeps the connection open, but a pooled client must not
    // reuse it this close to the server's own idle close.
    tokio::time::sleep(SERVER_IDLE_CLOSE - Duration::from_millis(500)).await;
    send(client.post(format!("{origin}{path}"))).await.unwrap();
    assert_eq!(
        drain(&mut log),
        vec![(1, path.to_owned()), (2, path.to_owned())]
    );
}

#[test]
fn only_reads_and_mints_are_repeatable() {
    let client = pooled();
    let post = |path: &str| {
        client
            .post(format!("http://127.0.0.1:1{path}"))
            .build()
            .unwrap()
    };
    for path in REPEATABLE_MINTS {
        assert!(is_retryable_request(&post(path)), "{path}");
    }
    for path in [
        "/v1/auth/token/refresh",
        "/v1/auth/agents/enroll",
        "/v1/commands/task_edit",
        "/v1/command-admissions/extra",
    ] {
        assert!(!is_retryable_request(&post(path)), "{path}");
    }
    let get = client
        .get("http://127.0.0.1:1/v1/command-admissions")
        .build()
        .unwrap();
    assert!(is_retryable_request(&get));
}
