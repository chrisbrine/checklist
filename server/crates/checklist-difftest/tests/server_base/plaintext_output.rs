use super::{ServerTestChild, memory};
use axum::{body::Bytes, http::StatusCode};
use checklist_api::base::limits::{KIB, MIB, ORDINARY_REQUESTS, TRANSIENT_BYTES};
use std::{
    net::{SocketAddr, TcpListener},
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpSocket, TcpStream},
    time::{sleep, timeout},
};

#[tokio::test]
async fn plaintext_slow_readers_hold_admission_and_bytes_until_disconnect() {
    timeout(Duration::from_secs(12), check_slow_readers())
        .await
        .expect("bounded plaintext output test");
}

async fn check_slow_readers() {
    let client_socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let operator_socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let unavailable = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = client_socket.local_addr().unwrap();
    let operator = operator_socket.local_addr().unwrap();
    let dependency = unavailable.local_addr().unwrap();
    drop((client_socket, operator_socket));
    let mut server = ServerTestChild::start(addr, operator, dependency, dependency);
    let url = format!("http://{addr}");
    server.wait_live(&url).await;
    let pid = server.0.id();
    let idle = memory::sample(pid).await;

    let stalled = hold_output_sockets(addr).await;

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let (loaded, disconnected) = check_output_recovery(&client, &url, stalled, pid).await;
    println!("plaintext server: idle {idle}; stalled {loaded}; disconnected {disconnected}");
    let rss_limit = idle.rss_kib + (TRANSIENT_BYTES / KIB) as u64;
    assert!(
        loaded.rss_kib < rss_limit,
        "stalled output RSS exceeded {rss_limit} KiB"
    );
    assert!(
        disconnected.rss_kib < rss_limit,
        "post-disconnect RSS exceeded {rss_limit} KiB"
    );
    server.stop().await;
}

async fn hold_output_sockets(addr: SocketAddr) -> Vec<TcpStream> {
    // Pipeline enough responses to fill the kernel send queue on each connection.
    // The receiver window is fixed before connect and these clients never read.
    let requests = format!("POST /fixture/project HTTP/1.1\r\nHost: {addr}\r\n\r\n").repeat(32);
    let mut stalled = Vec::new();
    for _ in 0..ORDINARY_REQUESTS {
        let socket = TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(4 * KIB as u32).unwrap();
        let mut peer: TcpStream = socket.connect(addr).await.unwrap();
        peer.write_all(requests.as_bytes()).await.unwrap();
        stalled.push(peer);
    }

    stalled
}

async fn check_output_recovery(
    client: &reqwest::Client,
    url: &str,
    stalled: Vec<TcpStream>,
    pid: u32,
) -> (memory::Usage, memory::Usage) {
    let ordinary = || async {
        client
            .post(format!("{url}/fixture/empty"))
            .send()
            .await
            .unwrap()
            .status()
    };
    timeout(Duration::from_secs(3), async {
        while ordinary().await != StatusCode::TOO_MANY_REQUESTS {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("slow sockets exhausted ordinary admission");

    // The document uses its own request slot and charges about 35 MiB, so its
    // refusal here isolates the shared byte budget from ordinary slot exhaustion.
    let mut document = vec![b'x'; 7 * MIB];
    document[0] = b'"';
    document[7 * MIB - 1] = b'"';
    let document = Bytes::from(document);
    let document_status = || async {
        client
            .post(format!("{url}/fixture/frame"))
            .body(document.clone())
            .send()
            .await
            .unwrap()
            .status()
    };
    assert_eq!(document_status().await, StatusCode::TOO_MANY_REQUESTS);
    let loaded = memory::sample(pid).await;
    assert_eq!(ordinary().await, StatusCode::TOO_MANY_REQUESTS);

    drop(stalled);
    timeout(Duration::from_secs(3), async {
        while ordinary().await != StatusCode::NO_CONTENT {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("ordinary admission recovered after disconnect");
    let disconnected = memory::sample(pid).await;
    assert_eq!(document_status().await, StatusCode::NO_CONTENT);

    (loaded, disconnected)
}
