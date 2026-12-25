//! Sends one request through the broker's channel and acknowledges its dispatch notice.

use checklist_client::commands::{
    FRAME_BYTES, Machine,
    mcp::channel::{
        BrokerIo, Disposition, SharedEnrollment, decode_frame, dispatch_acknowledgment, read_frame,
        write_frame,
    },
};
use serde_json::Value;
use std::time::Duration;
use tokio::{
    io::{BufReader, duplex, split},
    time::Instant,
};

/// A call after which the channel stays open.
pub(crate) async fn call_shared(
    machine: &mut Machine,
    session: &mut SharedEnrollment,
    request: Value,
    budget: Duration,
) -> Value {
    let (reply, disposition) = exchange_shared(machine, session, request, budget).await;
    assert!(disposition == Disposition::Continue);
    reply
}

pub(crate) async fn exchange_shared(
    machine: &mut Machine,
    session: &mut SharedEnrollment,
    request: Value,
    budget: Duration,
) -> (Value, Disposition) {
    let (broker, shim) = duplex(4096);
    let mut shim = BufReader::new(shim);
    let run = async move {
        let (reader, mut writer) = split(broker);
        let mut reader = BufReader::new(reader);
        let mut io = BrokerIo::new(&mut reader, &mut writer);
        session
            .exchange(
                machine,
                &mut io,
                async |_| Ok(None),
                request,
                Instant::now() + budget,
            )
            .await
    };
    let ack = async {
        if let Some(frame) = read_frame(&mut shim, FRAME_BYTES).await.unwrap() {
            let notice = decode_frame(&frame).unwrap();
            let cmd = serde_json::from_value(notice["dispatch_command_id"].clone()).unwrap();
            write_frame(&mut shim, &dispatch_acknowledgment(&notice["id"], cmd))
                .await
                .unwrap();
        }
    };
    let (reply, ()) = tokio::join!(run, ack);
    reply.unwrap().unwrap()
}
