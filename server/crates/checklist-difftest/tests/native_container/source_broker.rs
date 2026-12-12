use super::Case;
use checklist_client::{
    commands::{Attestor, Installation, Machine, Server, mcp::channel},
    transport::Trust,
};
use checklist_domain::identity::Origin;
use checklist_store_runtime::identity::IdentityService;
use serde_json::{Value, json};
use std::{io, net::TcpListener, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncWrite, BufReader, duplex, split},
    task::JoinHandle,
    time::{Instant, timeout},
};

struct NoArchive;

impl channel::SourceCapture for NoArchive {
    fn stage(&self, _: &[String], _: Instant) -> io::Result<(channel::StagedFile, Value)> {
        panic!("a foreign attempt reached archive staging");
    }
}

pub(super) async fn assert_refused(case: &Case, key: Attestor, selections: &[Value]) {
    let (server, task) = start(case).await;
    let identity = case.fixture.store.identity();
    let mut machine = Machine::resume(
        server.clone(),
        server.origin(),
        Installation {
            server_id: identity.server_id,
            incarnation: identity.incarnation,
        },
        key,
        json!(case.machine),
    )
    .unwrap();
    let (host, peer) = duplex(16 * 1024);
    let (host_read, mut host_write) = split(host);
    let (peer_read, mut peer_write) = split(peer);
    let mut host_read = BufReader::new(host_read);
    let host = channel::serve_with_workspace_and_source(
        &mut machine,
        &case.binding,
        &mut host_read,
        &mut host_write,
        async |_| Ok(None),
        channel::ChannelOptions {
            verified_workspace: Some("/fixture/scope"),
            source: Some(Arc::new(NoArchive)),
        },
    );
    let peer = async {
        let mut reader = BufReader::new(peer_read);
        assert_eq!(
            channel::read_value(&mut reader).await.unwrap(),
            json!({"ready":true})
        );
        for selection in selections {
            reject_selection(&mut reader, &mut peer_write, selection).await;
        }
        drop(peer_write);
    };
    let (host, ()) = timeout(Duration::from_secs(12), async { tokio::join!(host, peer) })
        .await
        .unwrap();
    host.unwrap();
    task.abort();
}

async fn reject_selection(
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    selection: &Value,
) {
    let mut request = json!({"id":1,"jsonrpc":"2.0","method":"tools/call","params":{
        "name":"work_source_capture","arguments":selection
    }});
    channel::stamp_deadline(&mut request, Instant::now() + Duration::from_secs(5)).unwrap();
    channel::write_frame(writer, &request).await.unwrap();
    let reply = channel::read_value(reader).await.unwrap();
    assert!(
        channel::dispatched_command(&reply, &json!(1))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        reply["result"]["structuredContent"]["error"]["code"], "SOURCE_ATTESTATION_REFUSED",
        "{reply}"
    );
}

async fn start(case: &Case) -> (Server, JoinHandle<()>) {
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = Origin::parse(&format!("https://{}", socket.local_addr().unwrap())).unwrap();
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let pem = cert.pem();
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
        pem.as_bytes().to_vec(),
        signing_key.serialize_pem().into_bytes(),
    )
    .await
    .unwrap();
    let (identity, _) = IdentityService::new(
        case.fixture.store.clone(),
        origin.clone(),
        crate::fixtures::RECOVERY_TEST_KEY,
        1,
    )
    .unwrap();
    let app = case
        .fixture
        .registry_with_identity(origin.clone(), Arc::new(identity))
        .routers()
        .ordinary;
    let task = tokio::spawn(async move {
        axum_server::from_tcp_rustls(socket, tls)
            .unwrap()
            .serve(app.into_make_service())
            .await
            .unwrap();
    });
    (
        Server::new(origin.as_str(), Trust::PemRoots(pem.as_bytes())).unwrap(),
        task,
    )
}
