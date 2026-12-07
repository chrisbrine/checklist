use crate::desktop_providers::codex::{
    SharedRequest, serve_shared_channel, shared_control_loop, shared_controller,
};
use checklist_client::{
    commands::{
        Attestor, Installation, Machine, Server, encode_secret,
        mcp::channel::{cancel_request, read_value, stamp_deadline, write_frame},
    },
    transport::Trust,
};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    io::BufReader,
    net::UnixStream,
    sync::Notify,
    time::{Instant, timeout},
};
use uuid::Uuid;

const FIRST: Uuid = Uuid::from_u128(11);
const SECOND: Uuid = Uuid::from_u128(12);

#[tokio::test]
async fn conversation_proof_local_codex_cancel_or_expiry_releases_only_the_selected_attempt() {
    check_request_end(true).await;
    check_request_end(false).await;
}

async fn check_request_end(cancel: bool) {
    let mut machine = fixture_machine();
    let (shim, broker) = UnixStream::pair().unwrap();
    let (input, mut output) = broker.into_split();
    let mut input = BufReader::new(input);
    let (supervisor, private) = UnixStream::pair().unwrap();
    let (control_input, mut control_output) = private.into_split();
    let mut control_input = BufReader::new(control_input);
    let stalled = Notify::new();
    let release_stall = Notify::new();
    let (controller, inbox) = shared_controller();
    let broker = serve_shared_channel(
        &mut machine,
        (&mut input, &mut output),
        async |request| controller.request(request).await,
        |_| panic!("no fixture thread is admitted"),
    );
    let control = shared_control_loop(&mut control_input, &mut control_output, inbox);
    let root = supervisor_fixture(supervisor, &stalled, &release_stall);
    let exchange = async {
        let mut shim = BufReader::new(shim);
        assert_eq!(read_value(&mut shim).await.unwrap(), json!({"ready":true}));
        let mut request = call(FIRST);
        if !cancel {
            stamp_deadline(&mut request, Instant::now() + Duration::from_millis(100)).unwrap();
        }
        write_frame(&mut shim, &request).await.unwrap();
        stalled.notified().await;
        if cancel {
            write_frame(&mut shim, &cancel_request(&json!(1)))
                .await
                .unwrap();
        }
        let reply = read_value(&mut shim).await.unwrap();
        if cancel {
            assert_eq!(reply["error"]["code"], -32800);
        } else {
            assert_eq!(
                reply["result"]["structuredContent"]["error"]["code"],
                "CHECKLIST_PROOF_UNAVAILABLE"
            );
        }
        release_stall.notify_one();
        verify_sibling(&mut shim).await;
    };
    let (result, control_result, (), ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(broker, control, exchange, root)
    })
    .await
    .unwrap();
    result.unwrap();
    control_result.unwrap();
}

async fn supervisor_fixture(supervisor: UnixStream, stalled: &Notify, release_stall: &Notify) {
    let mut supervisor = BufReader::new(supervisor);
    let request = decode_control(&mut supervisor).await;
    let SharedRequest::Candidate {
        thread: FIRST,
        attempt,
    } = request
    else {
        panic!("expected first candidate");
    };
    stalled.notify_one();
    release_stall.notified().await;
    write_frame(&mut supervisor, &json!({"current":false}))
        .await
        .unwrap();
    assert!(matches!(
        decode_control(&mut supervisor).await,
        SharedRequest::Release { thread: FIRST, attempt: released } if released == attempt
    ));
    write_frame(&mut supervisor, &Value::Null).await.unwrap();
    assert!(matches!(
        decode_control(&mut supervisor).await,
        SharedRequest::Candidate { thread: SECOND, .. }
    ));
    write_frame(&mut supervisor, &json!({"current":false}))
        .await
        .unwrap();
}

async fn decode_control(input: &mut BufReader<UnixStream>) -> SharedRequest {
    serde_json::from_value(read_value(input).await.unwrap()).unwrap()
}

async fn verify_sibling(shim: &mut BufReader<UnixStream>) {
    write_frame(shim, &call(SECOND)).await.unwrap();
    let reply = read_value(shim).await.unwrap();
    assert_eq!(
        reply["result"]["structuredContent"]["error"]["code"],
        "CHECKLIST_THREAD_UNAVAILABLE"
    );
    let mut forged = call(SECOND);
    let params = forged["params"].as_object_mut().unwrap();
    params.remove("_meta");
    params.insert("arguments".into(), json!({"threadId":FIRST}));
    write_frame(shim, &forged).await.unwrap();
    let reply = read_value(shim).await.unwrap();
    assert_eq!(
        reply["result"]["structuredContent"]["error"]["code"],
        "NOT_AUTHORIZED"
    );
}

fn call(thread: Uuid) -> Value {
    let mut request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"service_info","_meta":{"threadId":thread}}});
    stamp_deadline(&mut request, Instant::now() + Duration::from_secs(2)).unwrap();
    request
}

fn fixture_machine() -> Machine {
    let origin = "https://127.0.0.1:1";
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
        .unwrap();
    let secret = encode_secret(&[7; 32]);
    let access = Uuid::new_v4();
    let refresh = Uuid::new_v4();
    let credentials = json!({
        "issuer_id":"fixture-machine","issuer_generation":"1","audience":"machine",
        "access_token":format!("machine.access.{access}.{secret}"),
        "refresh_token":format!("machine.refresh.{refresh}.{secret}"),"expires_in":60,
    });
    Machine::resume(
        Server::new(origin, Trust::Platform).unwrap(),
        origin,
        Installation {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        },
        Attestor::from_pkcs8(key.as_ref()).unwrap(),
        credentials,
    )
    .unwrap()
}
