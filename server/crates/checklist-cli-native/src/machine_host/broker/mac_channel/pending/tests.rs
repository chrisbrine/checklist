use super::*;
use tokio::io::{AsyncWriteExt, duplex};

#[tokio::test]
async fn mac_supervisor_control_eof_interrupts_partial_pending_greeting() {
    let (control, supervisor) = duplex(128);
    let (reader, mut shim) = duplex(128);
    shim.write_all(b"{").await.unwrap();
    let mut control = BufReader::new(control);
    let mut reader = BufReader::new(reader);
    let origin = "https://checklist.example.test";
    let close = async {
        tokio::task::yield_now().await;
        drop(supervisor);
    };
    let (result, ()) = timeout(Duration::from_secs(1), async {
        tokio::join!(greeting(&mut control, &mut reader, origin), close)
    })
    .await
    .expect("control closure must interrupt the pending greeting");
    assert_eq!(result.unwrap_err().to_string(), refused().to_string());
}

#[tokio::test]
async fn mac_supervisor_pending_confirmation_refuses_buffered_reply_at_control_eof() {
    let (socket, supervisor) = UnixStream::pair().unwrap();
    let (input, output) = socket.into_split();
    let mut control = Control {
        input: BufReader::new(input),
        output,
        owner: 0,
    };
    let reply_then_close = async move {
        let mut supervisor = BufReader::new(supervisor);
        let request = read_frame(&mut supervisor, 256).await.unwrap().unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&request).unwrap(),
            json!({"kind":"confirm"})
        );
        write_frame(supervisor.get_mut(), &json!({"proof_current":true}))
            .await
            .unwrap();
        supervisor.get_mut().shutdown().await.unwrap();
    };
    let (result, ()) = timeout(Duration::from_secs(2), async {
        tokio::join!(confirm(&mut control, || Ok(())), reply_then_close)
    })
    .await
    .unwrap();
    assert_eq!(result.unwrap_err().to_string(), refused().to_string());
}
