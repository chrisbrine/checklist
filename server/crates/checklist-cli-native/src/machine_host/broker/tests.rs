use super::*;
use tokio::io::AsyncWriteExt;

const ORIGIN: &str = "https://fixture.test";

#[tokio::test]
async fn linux_broker_legacy_greeting_can_precede_credential_reception() {
    let (socket, mut shim) = UnixStream::pair().unwrap();
    write_frame(&mut shim, &json!({"origin":ORIGIN}))
        .await
        .unwrap();
    let (input, peer) = checked_greeting(socket).await;
    let mut reader = legacy_input(input, peer).unwrap();
    let frame = json!({"id":1,"method":"ping"});
    write_frame(&mut shim, &frame).await.unwrap();
    assert_eq!(read_value(&mut reader).await.unwrap(), frame);
}

#[tokio::test]
async fn linux_broker_legacy_greeting_refuses_additional_buffered_input() {
    let (socket, mut shim) = UnixStream::pair().unwrap();
    let greeting = format!(
        "{}\n{}\n",
        json!({"origin":ORIGIN}),
        json!({"id":1,"method":"ping"})
    );
    shim.write_all(greeting.as_bytes()).await.unwrap();
    let (input, peer) = checked_greeting(socket).await;
    assert!(legacy_input(input, peer).is_err());
}

async fn checked_greeting(
    socket: UnixStream,
) -> (BufReader<tokio::net::unix::OwnedReadHalf>, Arc<Peer>) {
    Peer::arm(&socket).unwrap();
    let peer = Arc::new(Peer::identify(&socket).unwrap());
    let (input, _output) = socket.into_split();
    let mut reader = BufReader::new(input);
    check_origin(&mut reader, ORIGIN).await.unwrap();
    (reader, peer)
}
