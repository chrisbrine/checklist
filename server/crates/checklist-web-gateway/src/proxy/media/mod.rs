mod control;
mod output;
mod request;
mod signed;
mod stage;
#[cfg(test)]
mod tests;
mod watch;

use super::{BAD_GATEWAY, Gateway, Receipt, UNAVAILABLE, failure, page};
use crate::{admission, config::Config, sessions::Session, transport::Peer, upstream};
use axum::{
    extract::ConnectInfo,
    http::{StatusCode, header, request::Parts},
    response::Response,
};
use checklist_domain::browser_media::{
    self as wire, Lease, MAX_RANGE, MAX_WHOLE, Resolved, Selector,
};
use control::{Control, Guard};
use request::{Destination, MediaRequest, Range};
use reqwest::Client;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::{Instant, timeout_at},
};

pub(super) const PREFIX: &str = "/v1/web/projects/";
const OBJECT_HOST: &str = "checklist-objects.nalgrove.home.arpa";
pub(crate) const OBJECT_AUTHORITY: &str = "checklist-objects.nalgrove.home.arpa:9443";
const ADMISSION: Duration = Duration::from_secs(30);
const TOTAL: Duration = Duration::from_secs(120);
const FULL: StatusCode = StatusCode::TOO_MANY_REQUESTS;

pub(super) struct Proxy {
    client: Client,
    spool: stage::Spool,
    global: Arc<Semaphore>,
    issuer: Arc<Semaphore>,
    stages: Arc<Semaphore>,
    spool_bytes: Arc<Semaphore>,
    range_bytes: Arc<Semaphore>,
    closing: Arc<Semaphore>,
}

impl Proxy {
    pub(super) fn new(config: &Config) -> crate::Result<Option<Self>> {
        let Some((address, ca, dir)) = config.objects()? else {
            return Ok(None);
        };
        Ok(Some(Self {
            client: upstream::pinned_client(ca, OBJECT_HOST, address)?,
            spool: stage::Spool::open(dir)?,
            global: Arc::new(Semaphore::new(8)),
            // Each profile authenticates exactly one configured reader issuer.
            issuer: Arc::new(Semaphore::new(2)),
            stages: Arc::new(Semaphore::new(2)),
            spool_bytes: Arc::new(Semaphore::new(1024 * 1024 * 1024)),
            range_bytes: Arc::new(Semaphore::new((MAX_RANGE * 2) as usize)),
            closing: Arc::new(Semaphore::new(8)),
        }))
    }

    fn charge(&self, size: u64, range: Option<Range>) -> Result<OwnedSemaphorePermit, StatusCode> {
        let (quota, length) = match range {
            Some(range) => (&self.range_bytes, range.length()),
            None => (&self.spool_bytes, size),
        };
        let permits = u32::try_from(length).map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        quota
            .clone()
            .try_acquire_many_owned(permits)
            .map_err(|_| FULL)
    }
}

impl Gateway {
    pub(super) async fn serve_media(
        &self,
        parts: &Parts,
        receipt: &mut Receipt,
    ) -> Result<Response, StatusCode> {
        let media = self.media.as_ref().ok_or(UNAVAILABLE)?;
        admission::browser_peer(&parts.headers, &self.config)?;
        receipt.caller = admission::Caller::Owner.label();
        let request = MediaRequest::parse(parts)?;
        let cookie = admission::session_cookie(&parts.headers)?;
        let session = self
            .sessions
            .get(cookie, &self.config.expected_login, true)?;
        let ConnectInfo(peer) = parts
            .extensions
            .get::<ConnectInfo<Peer>>()
            .ok_or(UNAVAILABLE)?;
        let deadline = (receipt.started + TOTAL).min(session.expiry());
        let attempt = Attempt {
            gateway: self,
            media,
            request,
            session: &session,
            parts,
            deadline,
        };
        let result = tokio::select! {
            biased;
            _ = self.stopping.cancelled() => Err(UNAVAILABLE),
            _ = session.revoked.cancelled() => Err(StatusCode::UNAUTHORIZED),
            _response = timeout_at(deadline, attempt.run(receipt.started + ADMISSION, peer)) =>
                _response.map_err(|_| StatusCode::GATEWAY_TIMEOUT)?,
        };
        match result {
            Ok(response) => {
                receipt.bytes = response_bytes(&response);
                Ok(response)
            }
            Err(StatusCode::FORBIDDEN) => {
                receipt.bytes = page::CAPABILITY_FORBIDDEN_BYTES;
                Ok(page::capability_forbidden())
            }
            Err(status @ StatusCode::UNAUTHORIZED) => Err(failure(&session, status)),
            Err(status) => Err(status),
        }
    }
}

fn response_bytes(response: &Response) -> usize {
    response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.parse::<usize>().ok())
        .unwrap_or(0)
}

struct Attempt<'a> {
    gateway: &'a Gateway,
    media: &'a Proxy,
    request: MediaRequest,
    session: &'a Session,
    parts: &'a Parts,
    deadline: Instant,
}

struct Admitted {
    resolved: Resolved,
    range: Option<Range>,
    charge: OwnedSemaphorePermit,
    lease: Lease,
    cleanup: Guard,
}

enum Admission {
    Open(Box<Admitted>),
    RangeRejected(u64),
}

impl Attempt<'_> {
    async fn run(self, admission_deadline: Instant, peer: &Peer) -> Result<Response, StatusCode> {
        let global = self
            .media
            .global
            .clone()
            .try_acquire_owned()
            .map_err(|_| FULL)?;
        let issuer = self
            .media
            .issuer
            .clone()
            .try_acquire_owned()
            .map_err(|_| FULL)?;
        let stage = self
            .media
            .stages
            .clone()
            .try_acquire_owned()
            .map_err(|_| FULL)?;
        let (access, admission) = timeout_at(admission_deadline, self.admit())
            .await
            .map_err(|_| StatusCode::GATEWAY_TIMEOUT)??;
        let admitted = match admission {
            Admission::Open(admitted) => *admitted,
            Admission::RangeRejected(size) => return Ok(request::range_error(size)),
        };
        self.deliver(admitted, access, peer, (global, issuer), stage)
            .await
    }

    async fn deliver(
        self,
        admitted: Admitted,
        access: crate::identity::Access,
        peer: &Peer,
        permits: (OwnedSemaphorePermit, OwnedSemaphorePermit),
        stage: OwnedSemaphorePermit,
    ) -> Result<Response, StatusCode> {
        let Admitted {
            resolved,
            range,
            charge,
            lease,
            cleanup,
        } = admitted;
        let reply =
            signed::fetch(&self.media.client, &lease, &self.request.selector, range).await?;
        let verified = stage::verify(reply, &lease, range, &self.media.spool, charge).await?;
        drop(stage);
        let presentation =
            output::Presentation::new(&self.request, &resolved, &verified.prefix, range.is_some())?;
        let (project, _, _) = lease.selector.exact();
        let hold = wire::Authority {
            project_id: project.to_owned(),
            hold_id: lease.hold_id,
            grant_id: lease.grant_id,
            object_id: lease.object_id,
            object_version: lease.object_version,
            sha256: lease.sha256,
        };
        let authority =
            watch::Authority::start(self.control(&access.token).post(wire::AUTHORITY, &hold))
                .await?;
        let deadline = self.deadline.min(access.expires);
        if deadline <= Instant::now() {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let authority = authority.monitor(watch::Delivery {
            stopping: self.gateway.stopping.clone(),
            revoked: self.session.revoked.clone(),
            close_connection: peer.close.clone(),
            deadline,
        });
        let body = output::DeliveryBody {
            verified,
            authority,
            _guard: cleanup,
            _permit: permits,
        };
        Ok(output::response(body, presentation, range, resolved.size))
    }

    async fn admit(&self) -> Result<(crate::identity::Access, Admission), StatusCode> {
        let access = self.gateway.access(self.session).await?;
        let control = self.control(&access.token);
        let selector = &self.request.selector;
        let resolved: Resolved =
            control::upstream_json(control.post(wire::RESOLVE, selector)).await?;
        if !selector.compatible(resolved.representation) || resolved.filename.len() > 4096 {
            return Err(BAD_GATEWAY);
        }
        let range = match self.range(&resolved) {
            Ok(range) => range,
            Err(_) => return Ok((access, Admission::RangeRejected(resolved.size))),
        };
        check_size(selector, resolved.size, range)?;
        let lease = self.lease(&control, resolved, range).await?;
        Ok((access, Admission::Open(Box::new(lease))))
    }

    async fn lease(
        &self,
        control: &Control<'_>,
        resolved: Resolved,
        range: Option<Range>,
    ) -> Result<Admitted, StatusCode> {
        let selector = &self.request.selector;
        let charge = self.media.charge(resolved.size, range)?;
        let raw = control.lease(selector, range).await?;
        let (project, _, _) = selector.exact();
        let cleanup = Guard::install(
            control,
            &self.media.closing,
            &self.gateway.config.issuer_id,
            project,
            &raw,
        )?;
        let lease: Lease = serde_json::from_value(raw).map_err(|_| BAD_GATEWAY)?;
        signed::check_lease(&lease, selector, &resolved, range)?;
        Ok(Admitted {
            resolved,
            range,
            charge,
            lease,
            cleanup,
        })
    }

    fn range(&self, resolved: &Resolved) -> Result<Option<Range>, StatusCode> {
        let range = Range::parse(&self.parts.headers, resolved.size)?;
        let destination = output::inline_destination(&resolved.content_type);
        let can_range = !self.request.download
            && matches!(destination, Some(Destination::Video | Destination::Audio))
            && destination == Some(self.request.destination);
        if range.is_some() && !can_range {
            return Err(StatusCode::RANGE_NOT_SATISFIABLE);
        }
        Ok(range)
    }

    fn control<'a>(&'a self, token: &'a str) -> Control<'a> {
        Control {
            api: &self.gateway.api,
            session: &self.session.upstream_id,
            token,
        }
    }
}

fn check_size(selector: &Selector, size: u64, range: Option<Range>) -> Result<(), StatusCode> {
    let maximum = match selector {
        Selector::ProjectIcon { .. } => wire::MAX_ICON,
        _ if range.is_none() => MAX_WHOLE,
        _ => return Ok(()),
    };
    if size > maximum {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(())
}
