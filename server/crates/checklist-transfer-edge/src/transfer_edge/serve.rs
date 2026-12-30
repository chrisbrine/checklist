//! Traced connection preflight, admission, and Garage transfer execution (`CL-1020`).

use std::net::IpAddr;

use checklist_domain::metrics::HttpMethod;
use tokio::net::TcpStream;
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::{Instant, timeout_at};
use tracing::Instrument as _;

use super::admission_end::{END_POLICY, finish_admission_with};
use super::http::{Head, Request, client_response};
use super::metrics::{TransferRoute, classify_transfer_route};
use super::transport::{Client, Socket};
use super::{Edge, Error, PREFLIGHT_DURATION, Pipe, db};

impl Edge {
    pub(super) async fn serve(&self, socket: TcpStream, permit: OwnedSemaphorePermit) {
        let started = Instant::now();
        let correlation_id = uuid::Uuid::new_v4();
        let span = tracing::info_span!(
            target: "checklist_transfer_edge::transfer",
            "transfer_request",
            correlation_id = %correlation_id,
            route = tracing::field::Empty,
            method = tracing::field::Empty,
            status = tracing::field::Empty,
        );
        self.serve_traced(socket, permit, started, span.clone())
            .instrument(span)
            .await;
    }

    async fn serve_traced(
        &self,
        socket: TcpStream,
        permit: OwnedSemaphorePermit,
        started: Instant,
        span: tracing::Span,
    ) {
        let deadline = Instant::now() + PREFLIGHT_DURATION;
        let Some(mut client) = self.handshake_client(socket, deadline).await else {
            return;
        };
        let Some((input, request, admission)) = self
            .admit_request(&mut client, deadline, started, &span)
            .await
        else {
            return;
        };
        drop(permit);
        self.run_admitted_transfer(client, (input, request, admission), started, span)
            .await;
    }

    async fn handshake_client(&self, socket: TcpStream, deadline: Instant) -> Option<Client> {
        let client = timeout_at(deadline, Client::handshake(socket, self.tls.clone()))
            .await
            .ok()?
            .ok()?;
        // TLS 1.3 clients omit SNI for IP addresses. The signed Host remains exact.
        let valid_sni = match client.server_name() {
            Some(name) => name == self.server_name,
            None => self
                .server_name
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok(),
        };
        valid_sni.then_some(client)
    }

    async fn admit_request(
        &self,
        client: &mut Client,
        deadline: Instant,
        started: Instant,
        span: &tracing::Span,
    ) -> Option<(Head, Request, db::Admission)> {
        let out = timeout_at(deadline, async {
            let input = Head::read(client).await?;
            let request = Request::parse(input.fields(), &self.host)?;
            let admission = self.authority.admit(&request, &self.buckets).await?;
            Ok((input, request, admission))
        })
        .await;
        match out {
            Ok(Ok(value)) => Some(value),
            Ok(Err(err)) => {
                let st = error_status_code(err);
                span.record("route", TransferRoute::Refused.as_str());
                span.record("method", HttpMethod::Other.as_str());
                span.record("status", st);
                self.metrics.record_request(
                    TransferRoute::Refused,
                    HttpMethod::Other,
                    st,
                    started.elapsed(),
                );
                let _ = timeout_at(deadline, client.refuse(client_response(err))).await;
                None
            }
            Err(_) => None,
        }
    }

    async fn run_admitted_transfer(
        &self,
        mut client: Client,
        (input, request, admission): (Head, Request, db::Admission),
        started: Instant,
        span: tracing::Span,
    ) {
        let route = classify_transfer_route(request.put, request.path(), &self.buckets);
        let method = if request.put {
            HttpMethod::Put
        } else {
            HttpMethod::Get
        };
        span.record("route", route.as_str());
        span.record("method", method.as_str());
        let _active_guard = self.metrics.enter_transfer();
        let pipe = Pipe {
            authority: &self.authority,
            admission: &admission,
        };
        let transfer = Box::pin(self.transfer(&pipe, &mut client, &request, input.tail()));
        let result = timeout_at(admission.deadline, transfer).await;
        let status = transfer_status(&result, request.range.is_some());
        span.record("status", status);
        self.metrics
            .record_request(route, method, status, started.elapsed());
        if matches!(result, Ok(Ok(())))
            && matches!(
                timeout_at(admission.deadline, pipe.finish_client(&mut client)).await,
                Ok(Ok(()))
            )
        {
            client.clean_close();
        }
        drop(client);
        finish_admission_with(
            admission.id,
            admission.grant.id,
            admission.deadline,
            END_POLICY,
            || self.authority.end(&admission),
        )
        .await;
    }

    async fn transfer(
        &self,
        pipe: &Pipe<'_>,
        client: &mut Client,
        req: &Request,
        initial: &[u8],
    ) -> Result<(), Error> {
        let op = if req.put { "put" } else { "get" };
        let gspan = tracing::info_span!(
            target: "checklist_transfer_edge::garage",
            "garage_transfer",
            op,
        );
        let started = Instant::now();
        let res = self
            .transfer_inner(pipe, client, req, initial)
            .instrument(gspan)
            .await;
        self.metrics
            .record_garage_op(req.put, res.is_ok(), started.elapsed());
        res
    }

    async fn transfer_inner(
        &self,
        pipe: &Pipe<'_>,
        client: &mut Client,
        req: &Request,
        initial: &[u8],
    ) -> Result<(), Error> {
        pipe.check().await?;
        let mut garage = self.connect_garage(pipe, req).await?;
        if !self
            .send_request_body(pipe, client, &mut garage, req, initial)
            .await?
        {
            return Ok(());
        }
        self.finish_garage_response(pipe, client, &mut garage, req.put)
            .await
    }

    async fn connect_garage(&self, pipe: &Pipe<'_>, req: &Request) -> Result<Socket, Error> {
        let sock = pipe
            .wait(async {
                TcpStream::connect(self.garage)
                    .await
                    .map_err(|_| Error::Backend)
            })
            .await?;
        let mut garage = Socket::garage(sock, req.put)?;
        let headers = req.to_garage(&self.host);
        pipe.to_garage(&mut garage, headers.as_bytes()).await?;
        Ok(garage)
    }

    async fn send_request_body(
        &self,
        pipe: &Pipe<'_>,
        client: &mut Client,
        garage: &mut Socket,
        req: &Request,
        initial: &[u8],
    ) -> Result<bool, Error> {
        if !req.put {
            let unexpected = !initial.is_empty() || client.has_buffered_plaintext()?;
            return (!unexpected).then_some(true).ok_or(Error::BadRequest);
        }
        match pipe.upload(client, garage, initial).await {
            Ok(()) => Ok(true),
            Err(err @ Error::Integrity) => {
                pipe.to_client(client, client_response(err)).await?;
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }

    async fn finish_garage_response(
        &self,
        pipe: &Pipe<'_>,
        client: &mut Client,
        garage: &mut Socket,
        put: bool,
    ) -> Result<(), Error> {
        let (result, response) = match pipe.read_garage_response(garage).await {
            Ok(value) => value,
            Err(err @ Error::Backend) => {
                return pipe.to_client(client, client_response(err)).await;
            }
            Err(err) => return Err(err),
        };
        if !put {
            return pipe
                .send_download(garage, client, response.as_bytes(), result.tail())
                .await;
        }
        if !result.tail().is_empty() {
            return Err(Error::Backend);
        }
        pipe.expect_eof(garage).await?;
        pipe.to_client(client, response.as_bytes()).await
    }
}

fn transfer_status(
    result: &Result<Result<(), Error>, tokio::time::error::Elapsed>,
    has_range: bool,
) -> u16 {
    match result {
        Ok(Ok(())) if has_range => 206,
        Ok(Ok(())) => 200,
        Ok(Err(err)) => error_status_code(*err),
        Err(_) => 504,
    }
}

const fn error_status_code(error: Error) -> u16 {
    match error {
        Error::BadRequest => 400,
        Error::Method => 405,
        Error::Capacity => 429,
        Error::Integrity => 422,
        Error::Backend => 502,
        Error::Unavailable => 503,
        Error::Deadline => 504,
        Error::Forbidden | Error::Closed => 403,
    }
}
