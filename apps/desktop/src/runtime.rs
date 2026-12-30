mod queue;
pub mod recovery;
use crate::window::Proxy;
use crate::{auth::Session, events, ipc::Signal, journal::Intent, objects::Objects};
use anyhow::{Context, Result, ensure};
use checklist_desktop_core::{
    BridgeDispatch, BridgeReply, DesktopError, PageProject, TransportReply,
};
pub use queue::Queue;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::{sync::watch, task::JoinHandle};
use uuid::Uuid;

pub const BOOT: &str = "/v1/workspace/bootstrap";
#[derive(Clone)]
pub struct Shared {
    session: Arc<Mutex<Session>>,
    pub link: watch::Sender<recovery::Link>,
    pub current: watch::Sender<checklist_desktop_core::DesktopTransport>,
}

impl Shared {
    pub fn new(session: Session) -> Self {
        let (current, _) = watch::channel(session.transport.clone());
        Self {
            session: Arc::new(Mutex::new(session)),
            link: watch::channel(recovery::Link::Online).0,
            current,
        }
    }
    pub(crate) async fn access(&self) -> Result<tokio::sync::MutexGuard<'_, Session>> {
        self.guarded().await
    }
}

pub enum Job {
    Capability(Box<crate::capabilities::Work>),
    Request(Box<BridgeDispatch>),
    Verify(crate::workspace::Selection),
}

pub struct Worker {
    proxy: Proxy,
    objects: Objects,
    stream: Option<JoinHandle<()>>,
    subscription: watch::Receiver<bool>,
    shared: Shared,
}

pub async fn snapshot(session: &Session) -> Result<(Vec<PageProject>, Option<String>)> {
    let reply = session.transport.read(BOOT, None).await?;
    if reply.status != 200 {
        let status = reqwest::StatusCode::from_u16(reply.status)?;
        anyhow::bail!(checklist_client_transport::Error::Http(status))
    }
    parse_snapshot(reply).map_err(|_| crate::recovery::Issue::InvalidReply.into())
}

fn parse_snapshot(reply: TransportReply) -> Result<(Vec<PageProject>, Option<String>)> {
    let data: Value = serde_json::from_str(reply.body.as_deref().context("no workspace")?)?;
    let rows = data["data"]["projects"]
        .as_array()
        .context("missing projects")?;
    let projects = rows
        .iter()
        .map(|row| {
            Ok(PageProject::new(
                row["id"].as_str().context("missing project ID")?,
                row["name"].as_str().context("missing project name")?,
                row["archived"] == true,
            )?)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((projects, data["event_cursor"].as_str().map(str::to_owned)))
}

pub fn start(
    shared: Shared,
    proxy: Proxy,
    view: Uuid,
    subscription: watch::Receiver<bool>,
) -> Queue {
    let (tx, mut rx) = Queue::open();
    let mut worker = Worker {
        shared: shared.clone(),
        subscription,
        proxy,
        objects: Objects::default(),
        stream: None,
    };
    tokio::spawn(async move {
        loop {
            let input = tokio::select! {
                input=rx.recv()=>input,
                _=tokio::time::sleep(std::time::Duration::from_secs(20))=>{
                    drop(shared.access().await);
                    continue;
                }
            };
            let Some((number, dispatch)) = input else {
                break;
            };
            let Some(access) = queue::dispatch(&shared, &rx).await else {
                break;
            };
            let result = match access {
                Ok(session) => match dispatch {
                    Job::Request(message) => worker.execute(&session, *message).await,
                    Job::Capability(work) => work.run(&session).await,
                    Job::Verify(selected) => selected.verify(&session).await,
                },
                Err(error) => Err(error),
            };
            if let Err(error) = &result {
                shared.failed(error);
            }
            let reply = job_reply(view, number, result);
            if worker.proxy.send_event(Signal::Reply(reply)).is_err() {
                break;
            }
        }
        if let Some(stream) = worker.stream {
            stream.abort()
        }
    });
    tx
}

fn job_reply(view: Uuid, number: u64, result: Result<Value>) -> BridgeReply {
    match result {
        Ok(data) => {
            BridgeReply::success(view, number, data.as_object().cloned().unwrap_or_default())
        }
        Err(_) => BridgeReply::failure(
            view,
            number,
            &DesktopError::HostHook("Checklist request unconfirmed"),
        ),
    }
}

impl Worker {
    async fn execute(&mut self, session: &Session, dispatch: BridgeDispatch) -> Result<Value> {
        let reply = match dispatch {
            BridgeDispatch::HttpRead {
                path, validator, ..
            } => self.read(session, &path, &validator).await?,
            BridgeDispatch::HttpCommand {
                method: route,
                command_id,
                project_id,
                args,
                ..
            }
            | BridgeDispatch::HttpWrite {
                path: route,
                command_id,
                project_id,
                args,
                ..
            } => {
                let intent = Intent {
                    route,
                    project: project_id.clone(),
                    args,
                };
                let reply = write(session, intent, command_id).await?;
                self.objects.project(reply, project_id.as_deref())?
            }
            BridgeDispatch::HttpTransfer { request, .. } => {
                return self.objects.send(session, request).await;
            }
            BridgeDispatch::Reply(_) => anyhow::bail!("unexpected local reply"),
        };
        response(reply)
    }

    async fn read(
        &mut self,
        session: &Session,
        path: &str,
        validator: &str,
    ) -> Result<TransportReply> {
        if matches!(path, BOOT | "/v1/projects") {
            return self.projects(session, path == BOOT).await;
        }
        let resource = path.split('?').next().unwrap_or_default();
        let path = if checklist_wire::browser_write::is_owner_read_path(resource) {
            native_path(path)?
        } else {
            format!("/v1/owner/web{path}")
        };
        session
            .transport
            .read(&path, Some(validator))
            .await
            .map_err(Into::into)
    }

    async fn projects(&mut self, session: &Session, boot: bool) -> Result<TransportReply> {
        let (projects, cursor) = snapshot(session).await?;
        let rows: Vec<Value> = projects
            .iter()
            .map(|p| {
                json!({"id":p.id,"selector":p.selector,
            "name":p.name,"archived":p.archived,"tickets_readable":true,"writable_actions":["*"]})
            })
            .collect();
        let mut data = json!({"data":{"projects":rows}});
        if boot {
            data["events_covered"] = json!(cursor.is_some());
            if cursor.is_some() {
                data["event_cursor"] = json!("view_0");
            }
            if let Some(task) = self.stream.take() {
                task.abort()
            }
            self.stream = Some(tokio::spawn(events::listen(
                self.shared.clone(),
                self.subscription.clone(),
                cursor,
                self.proxy.clone(),
            )));
        }
        let _ = self.proxy.send_event(Signal::Scope(projects));
        Ok(TransportReply {
            status: 200,
            content_type: "application/json".into(),
            etag: None,
            body: Some(data.to_string()),
        })
    }
}

pub(crate) async fn write(session: &Session, intent: Intent, id: Uuid) -> Result<TransportReply> {
    match intent.method()? {
        "integration_credential_stage" | "integration_app_flow_start" => {
            crate::transient::stage(session, intent, id).await
        }
        "upload_reissue" => crate::transient::reissue(session, &intent).await,
        _ => intent.submit(session, id).await,
    }
}

pub fn native_path(path: &str) -> Result<String> {
    let Some(rest) = path.strip_prefix("/v1/projects/") else {
        return Ok(path.into());
    };
    let (selector, tail) = rest.split_once('/').context("project route required")?;
    let id = checklist_wire::browser_selector::decode(selector).context("invalid selector")?;
    let mut url = reqwest::Url::parse("https://localhost/v1/")?;
    url.path_segments_mut()
        .expect("base URL")
        .pop_if_empty()
        .push("projects")
        .push(&id);
    Ok(format!("{}/{tail}", url.path()))
}

fn response(reply: TransportReply) -> Result<Value> {
    let mut data = json!({"status":reply.status,"type":reply.content_type,"etag":reply.etag});
    check_public(&data)?;
    if let Some(body) = reply.body {
        let json: Value = serde_json::from_str(&body)?;
        check_public(&json)?;
        data["body"] = Value::String(body);
    }
    Ok(data)
}

pub fn check_public(data: &Value) -> Result<()> {
    match data {
        Value::Object(fields) => {
            for (name, v) in fields {
                ensure!(
                    !matches!(
                        name.to_ascii_lowercase().as_str(),
                        "secret_payload"
                            | "authorization"
                            | "access_token"
                            | "refresh_token"
                            | "command_admission"
                            | "claim_token"
                            | "signature"
                            | "signed_envelope"
                            | "machine_proof"
                            | "target_path"
                            | "owner_proof"
                            | "private_key"
                            | "challenge_nonce"
                            | "x-checklist-grant"
                    ),
                    "private credential in response"
                );
                check_public(v)?;
            }
        }
        Value::Array(values) => {
            for v in values {
                check_public(v)?
            }
        }
        Value::String(s) => ensure!(
            !s.contains("owner.access.")
                && !s.contains("owner.refresh.")
                && !s.to_ascii_lowercase().contains("x-amz-signature="),
            "private credential in response"
        ),
        _ => {}
    }
    Ok(())
}
