use super::{
    Error, Fault, HeaderValue, KIB, Request, Response, Router, Routes, State, StatusCode,
    StrictJson, Uuid, Value, bearer, error, fault_status, header, json, post, reply, singleton,
    to_bytes,
};
use serde::de::DeserializeOwned;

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
    let result = async {
        let access = bearer(&parts.headers)?;
        if parts.uri.query().is_some() {
            return Err(Error::InvalidInput.into());
        }
        if singleton(&parts.headers, "content-encoding")?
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
    let mut response = match result {
        Ok(data) => reply(
            &routes,
            &parts.extensions,
            StatusCode::OK,
            &json!({"data":data,"request_id":Uuid::new_v4()}),
        ),
        Err(fault) => {
            let (code, status, details) = fault_status(fault);
            error(
                &routes,
                &parts.extensions,
                status,
                (code, details),
                None,
                "unknown",
            )
        }
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
