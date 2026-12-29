use super::sys::{TCP_CLOSE, TCP_CLOSE_WAIT};
use super::*;
use rustls::{
    ClientConfig, ClientConnection, Connection, RootCertStore,
    pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
};
use std::time::Duration;
use tokio::{io::AsyncWriteExt, net::TcpListener, time::timeout};

#[tokio::test]
async fn full_tls_records_preserve_ciphertext_left_in_the_socket_read() {
    let records = [
        &[0x51; 16 * 1024][..],
        &[0x62; 100][..],
        &[0x72; 16 * 1024][..],
    ];
    let (mut client, _writer) = client_with_records(&records).await;
    let expected = records.concat();
    timeout(
        Duration::from_secs(1),
        receive_records(&mut client, &expected),
    )
    .await
    .expect("records did not drain");
}

#[tokio::test]
async fn upload_borrows_a_full_tls_record_and_preserves_the_buffered_tail() {
    let record = [0x51; 16 * 1024];
    let (mut client, _writer) = client_with_records(&[&record, &[0x62]]).await;
    assert_eq!(client.upload_chunk().await.unwrap(), record);
    client.consume_upload(record.len() - 1);
    let mut last = [0];
    assert_eq!(client.receive(&mut last).await.unwrap(), 1);
    assert_eq!(last, [0x51]);
    assert!(client.has_buffered_plaintext().unwrap());
    assert_eq!(client.upload_chunk().await.unwrap(), [0x62]);
}

#[tokio::test]
async fn ready_upload_reads_records_and_returns_when_input_would_block() {
    let record = [0x51; 16 * 1024];
    let (mut client, _writer) = client_with_records(&[&record, &[0x62]]).await;
    let until = Instant::now() + Duration::from_secs(1);
    for expected in [&record[..], &[0x62]] {
        tokio::time::timeout_at(until, check_ready_record(&mut client, expected, until))
            .await
            .unwrap();
    }
    assert_eq!(client.try_upload_chunk(until).unwrap(), None);
}

async fn check_ready_record(client: &mut Client, expected: &[u8], until: Instant) {
    loop {
        if let Some(bytes) = client.try_upload_chunk(until).unwrap() {
            assert_eq!(bytes, expected);
            client.consume_upload(expected.len());
            return;
        }
        client.socket.stream.readable().await.unwrap();
    }
}

async fn client_with_records(records: &[&[u8]]) -> (Client, TcpStream) {
    let (mut peer, tls) = connected_tls();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut writer = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (stream, _) = listener.accept().await.unwrap();
    let socket = Socket {
        stream,
        output_limit: SOCKET_BYTES,
    };
    for record in records {
        peer.writer().write_all(record).unwrap();
    }
    let mut encrypted = Vec::new();
    while peer.wants_write() {
        peer.write_tls(&mut encrypted).unwrap();
    }
    writer.write_all(&encrypted).await.unwrap();
    (Client::new(socket, tls), writer)
}

async fn receive_records(client: &mut Client, expected: &[u8]) {
    let mut received = Vec::new();
    let mut chunk = [0; CHUNK_BYTES];
    while received.len() < expected.len() {
        let count = client.receive(&mut chunk).await.unwrap();
        assert_ne!(count, 0);
        received.extend_from_slice(&chunk[..count]);
        if received.len() == 16 * 1024 {
            assert!(client.has_buffered_plaintext().unwrap());
        }
    }
    assert_eq!(received, expected);
}

#[test]
fn peer_fin_stops_an_unacknowledged_close_alert_only() {
    assert_eq!(require_drain(TCP_CLOSE_WAIT, Drain::Application), Ok(()));
    assert_eq!(
        require_drain(TCP_CLOSE_WAIT, Drain::CloseNotify),
        Err(Error::Closed)
    );
    assert_eq!(
        require_drain(TCP_CLOSE, Drain::Application),
        Err(Error::Closed)
    );
    assert_eq!(
        require_drain(TCP_CLOSE, Drain::CloseNotify),
        Err(Error::Closed)
    );
}

#[test]
fn output_poll_backoff_doubles_and_caps() {
    let mut delay = OUTPUT_POLL_MIN;
    let mut observed = Vec::new();
    for _ in 0..8 {
        observed.push(delay);
        delay = next_output_poll(delay);
    }
    assert_eq!(
        observed,
        vec![
            Duration::from_millis(2),
            Duration::from_millis(4),
            Duration::from_millis(8),
            Duration::from_millis(16),
            Duration::from_millis(32),
            Duration::from_millis(64),
            Duration::from_millis(64),
            Duration::from_millis(64),
        ]
    );
}

fn connected_tls() -> (Connection, ServerConnection) {
    let fixture = rcgen::generate_simple_self_signed(vec!["objects.test".into()]).unwrap();
    let cert = fixture.cert.der().clone();
    let mut roots = RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let peer = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let mut server = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                fixture.signing_key.serialize_der(),
            )),
        )
        .unwrap();
    server.send_tls13_tickets = 0;
    let mut peer = Connection::Client(
        ClientConnection::new(Arc::new(peer), "objects.test".try_into().unwrap()).unwrap(),
    );
    let mut server = Connection::Server(ServerConnection::new(Arc::new(server)).unwrap());
    while peer.is_handshaking() || server.is_handshaking() {
        relay(&mut peer, &mut server);
        relay(&mut server, &mut peer);
    }
    let Connection::Server(server) = server else {
        unreachable!()
    };
    (peer, server)
}

fn relay(sender: &mut Connection, receiver: &mut Connection) {
    let mut wire = Vec::new();
    while sender.wants_write() {
        sender.write_tls(&mut wire).unwrap();
    }
    let mut wire = wire.as_slice();
    while !wire.is_empty() {
        assert_ne!(receiver.read_tls(&mut wire).unwrap(), 0);
        receiver.process_new_packets().unwrap();
    }
}
