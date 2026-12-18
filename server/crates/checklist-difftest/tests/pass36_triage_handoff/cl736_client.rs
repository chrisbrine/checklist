//! Real `checklist-client` (`serve_with_workspace_and_source` + `SourceCapture`) broker
//! server and duplex client harness for CL-736.

use super::bootstrap::{HostBundle, STORAGE_ID, WORKSPACE_ROOT};
use super::env::{Env, Value, json};
use crate::{identity_fixture::RECOVERY_TEST_KEY, pass36_https::make_tls};
use axum::{Json, http::header, response::IntoResponse};
use checklist_api_registry::registry::{BOUNDED_RAW_BYTES, Config, Registry};
use checklist_client::{
    commands::{
        Attestor, Installation, Machine, Server,
        mcp::channel::{self, ChannelOptions, FileScopeCommand, SourceCapture},
    },
    transport::Trust,
};
use checklist_domain::{
    authority::{FILE_SCOPE_PURPOSE, FileScope, FileScopeReport, RequestedFile, SignedFileScopes},
    identity::{Envelope, Origin},
};
use checklist_store_runtime::identity::IdentityService;
use std::{io, net::TcpListener, sync::Arc, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{
    io::{BufReader, DuplexStream, ReadHalf, WriteHalf, duplex, split},
    sync::Semaphore,
    task::JoinHandle,
    time::Instant,
};
use uuid::Uuid;

pub(super) struct BrokerServer {
    pub(super) origin: String,
    roots_pem: String,
    handle: JoinHandle<()>,
}

impl Drop for BrokerServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl BrokerServer {
    /// Spawn a loopback HTTPS registry whose `IdentityService` origin matches the TLS listener,
    /// sharing `env.fixture.pool` and `env.fixture.store`, so `serve_with_workspace_and_source`
    /// enrolls live broker sessions over `/v1/broker/sessions` with the exact same database.
    pub(super) async fn start(env: &Env) -> Self {
        let (roots_pem, tls) = make_tls().await;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin_str = format!(
            "https://localhost:{}",
            listener.local_addr().unwrap().port()
        );
        let origin = Origin::parse(&origin_str).unwrap();
        let (identity, _) = IdentityService::new(
            env.fixture.store.clone(),
            origin.clone(),
            RECOVERY_TEST_KEY,
            1,
        )
        .unwrap();
        let registry = Registry::new(
            Config {
                pool: env.fixture.pool.clone(),
                store: env.fixture.store.clone(),
                identity: Arc::new(identity),
                verifier: *RECOVERY_TEST_KEY,
                cursor_key: [36; 32],
                key_version: 1,
                origin,
                transfer_origin: None,
                objects: None,
            },
            tokio::sync::watch::channel(()).1,
            |_, value| Json(value.clone()).into_response(),
            |_, raw| ([(header::CONTENT_TYPE, "application/json")], raw.to_owned()).into_response(),
            |ext, bytes| {
                let n = bytes.try_into().ok()?;
                ext.get::<Arc<Semaphore>>()?
                    .clone()
                    .try_acquire_many_owned(n)
                    .ok()
            },
        );
        let routes = registry.routers();
        let app = registry
            .protect_mcp(routes.mcp)
            .merge(routes.ordinary)
            .layer(axum::Extension(Arc::new(Semaphore::new(BOUNDED_RAW_BYTES))));
        let handle = tokio::spawn(async move {
            let _ = axum_server::from_tcp_rustls(listener, tls)
                .unwrap()
                .serve(app.into_make_service())
                .await;
        });
        Self {
            origin: origin_str,
            roots_pem,
            handle,
        }
    }
}

struct HostSourceCapture {
    host: Arc<HostBundle>,
    server_id: Uuid,
    incarnation: Uuid,
    origin: String,
}

fn resolve_scopes(files: &[RequestedFile], frozen: bool) -> io::Result<Vec<FileScope>> {
    let mut resolved = Vec::with_capacity(files.len());
    for file in files {
        let canonical = resolve_path(&file.path, frozen)?;
        resolved.push(FileScope {
            storage_id: STORAGE_ID.into(),
            canonical_path: canonical.clone(),
            declared_path: canonical,
            access: file.access,
        });
    }
    Ok(resolved)
}

fn resolve_path(path: &str, frozen: bool) -> io::Result<String> {
    if !frozen {
        return Ok(format!("{WORKSPACE_ROOT}/{path}"));
    }
    if !path.starts_with(WORKSPACE_ROOT) {
        return Err(io::Error::other("FILE_SCOPE_OUTSIDE_WORKSPACE"));
    }
    Ok(path.to_owned())
}

impl SourceCapture for HostSourceCapture {
    fn prove_file_scopes(
        &self,
        command: FileScopeCommand<'_>,
        files: &[RequestedFile],
    ) -> io::Result<SignedFileScopes> {
        let report = FileScopeReport {
            binding: command.binding.clone(),
            root: WORKSPACE_ROOT.into(),
            storage: STORAGE_ID.into(),
            files: resolve_scopes(files, command.uses_frozen_scopes())?,
        };
        let exp = OffsetDateTime::now_utc().unix_timestamp() + 30;
        let expires_at = OffsetDateTime::from_unix_timestamp(exp)
            .map_err(io::Error::other)?
            .format(&Rfc3339)
            .map_err(io::Error::other)?;
        let payload_sha256 = report
            .payload(command.arguments)
            .map_err(|e| io::Error::other(e.to_string()))?;
        let nonce = command
            .admission
            .strip_prefix("v1.")
            .ok_or_else(|| io::Error::other("invalid command admission"))?;
        let envelope = Envelope {
            v: 1,
            purpose: FILE_SCOPE_PURPOSE.to_owned(),
            server_id: self.server_id,
            incarnation: self.incarnation,
            origin: self.origin.clone(),
            issuer_id: self.host.machine.issuer_id.clone(),
            issuer_generation: self.host.machine.issuer_generation.clone(),
            challenge_id: command.command,
            challenge_nonce: nonce.to_owned(),
            expires_at: expires_at.clone(),
            method: command.method.to_owned(),
            project_id: Some(command.project.to_owned()),
            command_id: command.command,
            payload_sha256,
        };
        Ok(SignedFileScopes {
            signature: self.host.key.sign(&envelope),
            expires_at,
            report,
        })
    }
}

pub(super) struct BrokerClient {
    pub(super) session_id: String,
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    next_id: u64,
    task: JoinHandle<io::Result<()>>,
}

impl Drop for BrokerClient {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl BrokerClient {
    pub(super) async fn open(
        env: &Env,
        broker_srv: &BrokerServer,
        host: &Arc<HostBundle>,
        conversation: &str,
    ) -> Self {
        let mut machine = resume_machine(env, broker_srv, host);
        let binding = broker_binding(host, conversation);
        let id = env.fixture.store.identity();
        let source: Arc<dyn SourceCapture> = Arc::new(HostSourceCapture {
            host: Arc::clone(host),
            server_id: id.server_id,
            incarnation: id.incarnation,
            origin: broker_srv.origin.clone(),
        });
        let (broker, peer) = duplex(64 * 1024);
        let (broker_read, mut broker_write) = split(broker);
        let (peer_read, peer_write) = split(peer);
        let task = tokio::spawn(async move {
            let mut broker_read = BufReader::new(broker_read);
            channel::serve_with_workspace_and_source(
                &mut machine,
                &binding,
                &mut broker_read,
                &mut broker_write,
                async |_| Ok(None),
                ChannelOptions {
                    verified_workspace: Some(WORKSPACE_ROOT),
                    source: Some(source),
                },
            )
            .await
        });
        let mut reader = BufReader::new(peer_read);
        assert_eq!(
            channel::read_value(&mut reader).await.unwrap(),
            json!({"ready": true})
        );
        let session_id: String = sqlx::query_scalar(
            "SELECT session_id::text FROM checklist.identity_broker_sessions
             WHERE attestation->>'conversation'=$1",
        )
        .bind(conversation)
        .fetch_one(&env.fixture.pool)
        .await
        .unwrap();
        Self {
            session_id,
            reader,
            writer: peer_write,
            next_id: 1,
            task,
        }
    }

    pub(super) async fn call(&mut self, tool: &str, args: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let mut req = json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": tool, "arguments": args}
        });
        channel::stamp_deadline(&mut req, Instant::now() + Duration::from_secs(10)).unwrap();
        channel::write_frame(&mut self.writer, &req).await.unwrap();
        let msg = read_after_dispatch(&mut self.reader, &mut self.writer, id).await;
        assert_eq!(msg["jsonrpc"], "2.0", "{msg}");
        assert!(msg.get("error").is_none(), "rpc error on {tool}: {msg}");
        msg["result"].clone()
    }
}

async fn read_after_dispatch(
    reader: &mut BufReader<ReadHalf<DuplexStream>>,
    writer: &mut WriteHalf<DuplexStream>,
    id: u64,
) -> Value {
    let msg = channel::read_value(reader).await.unwrap();
    let Some(cmd) = channel::dispatched_command(&msg, &json!(id)).unwrap() else {
        return msg;
    };
    let ack = channel::dispatch_acknowledgment(&json!(id), cmd);
    channel::write_frame(writer, &ack).await.unwrap();
    channel::read_value(reader).await.unwrap()
}

fn broker_binding(
    host: &HostBundle,
    conversation: &str,
) -> checklist_domain::identity::BrokerBinding {
    let mut binding = host.binding.clone();
    binding.conversation = conversation.into();
    binding.capabilities = [
        "task_context",
        "work_claim",
        "work_checkpoint",
        "work_delegate",
        "work_handoff_accept",
        "work_child_accept",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    binding
}

fn resume_machine(env: &Env, broker_srv: &BrokerServer, host: &HostBundle) -> Machine {
    let trust = Trust::PemRoots(broker_srv.roots_pem.as_bytes());
    let server = Server::new(&broker_srv.origin, trust).unwrap();
    let id = env.fixture.store.identity();
    let attestor = Attestor::from_pkcs8(&host.pkcs8).unwrap();
    Machine::resume(
        server,
        &broker_srv.origin,
        Installation {
            server_id: id.server_id,
            incarnation: id.incarnation,
        },
        attestor,
        json!(host.machine),
    )
    .unwrap()
}
