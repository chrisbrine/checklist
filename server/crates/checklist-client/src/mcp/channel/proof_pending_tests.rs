use super::*;
use tokio::io::{BufReader, DuplexStream};

#[tokio::test]
async fn pending_catalog_and_fixed_delivery_are_the_only_paths_to_proof() {
    let frame = timeout(Duration::from_secs(2), exchange_fixture())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(decode_frame(&frame).unwrap(), proof_call());
}

async fn exchange_fixture() -> io::Result<Vec<u8>> {
    let (broker, shim) = tokio::io::duplex(64 * 1024);
    let (read, mut write) = tokio::io::split(broker);
    let mut read = BufReader::new(read);
    let server = wait_for_proof(&mut read, &mut write, "fixture", assert_delivery);
    let (frame, ()) = tokio::join!(server, request_fixture(shim));
    frame
}

async fn assert_delivery(sealed: &str) -> io::Result<()> {
    assert_eq!(sealed, "fixture");
    Ok(())
}

async fn request_fixture(shim: DuplexStream) {
    let mut shim = BufReader::new(shim);
    write_frame(
        &mut shim,
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"message_send"}}),
    )
    .await
    .unwrap();
    let refused = read_value(&mut shim).await.unwrap();
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["code"],
        "NOT_AUTHORIZED"
    );
    write_frame(
        &mut shim,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    )
    .await
    .unwrap();
    let tools = read_value(&mut shim).await.unwrap();
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(tools["result"]["tools"][0]["name"], CONVERSATION_PROOF_TOOL);
    write_frame(&mut shim, &proof_call()).await.unwrap();
}

#[tokio::test]
async fn pending_proof_before_delivery_and_eof_fail_closed() {
    let bytes = serde_json::to_vec(&proof_call()).unwrap();
    let early = [bytes.as_slice(), b"\n"].concat();
    assert_closed(&early).await;
    assert_closed(b"").await;
}

async fn assert_closed(mut raw: &[u8]) {
    let result = wait_for_proof(&mut raw, &mut tokio::io::sink(), "fixture", async |_| {
        panic!("no catalog before delivery")
    })
    .await;
    assert!(result.is_err());
}

fn proof_call() -> Value {
    json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
        "name":CONVERSATION_PROOF_TOOL,"arguments":{"sealed_challenge":"fixture"}
    }})
}
