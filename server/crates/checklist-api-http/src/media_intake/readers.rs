use super::{
    Error, Fault, KIB, Reply, Request, Response, Router, Routes, State, Value, bearer,
    intake_fault, json, post, single,
};
use crate::{base::receipt::ReceiptKind, identity::StrictJson};
use axum::{body::to_bytes, http::StatusCode};
use serde::de::DeserializeOwned;
use uuid::Uuid;

#[derive(Clone, Copy)]
enum Reader {
    Original,
    Example,
    Release,
}

const READERS: [(&str, Reader); 3] = [
    ("/v1/commands/media_original_read", Reader::Original),
    ("/v1/commands/media_example_read_lease", Reader::Example),
    ("/v1/commands/media_example_read_release", Reader::Release),
];

pub fn reader_paths() -> impl Iterator<Item = &'static str> {
    READERS.into_iter().map(|(path, _)| path)
}

pub(super) fn mount(mut router: Router<Routes>) -> Router<Routes> {
    for (path, reader) in READERS {
        router = router.route(
            path,
            post(move |State(routes): State<Routes>, request| handle(routes, reader, request)),
        );
    }
    router
}

fn input<T: DeserializeOwned>(value: Value) -> Result<T, Fault> {
    serde_json::from_value(value).map_err(|_| Error::InvalidInput.into())
}

async fn handle(routes: Routes, reader: Reader, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let reply = Reply::new(routes.respond, &parts.extensions, ReceiptKind::Media);
    let result = async {
        let access = bearer(&parts.headers)?;
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        if single(&parts.headers, "content-encoding")?
            .is_some_and(|encoding| !encoding.trim().eq_ignore_ascii_case("identity"))
        {
            return Err(Fault::Rule("UNSUPPORTED_ENCODING", json!({})));
        }
        let bytes = to_bytes(body, 16 * KIB)
            .await
            .map_err(|_| Fault::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
        let StrictJson(args) = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidInput)?;
        match reader {
            Reader::Original => routes.service.original_read(access, &input(args)?).await,
            Reader::Example => routes.service.example_read(access, &input(args)?).await,
            Reader::Release => routes.service.example_release(access, &input(args)?).await,
        }
    }
    .await;
    match result {
        Ok(data) => reply.json(
            StatusCode::OK,
            &json!({ "data": data, "request_id": Uuid::new_v4() }),
        ),
        Err(fault) => intake_fault(&reply, fault, None),
    }
}
