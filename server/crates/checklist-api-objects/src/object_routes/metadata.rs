use super::*;
use axum::extract::Query;
use checklist_domain::identity::identifier_valid;
use checklist_object_operations::reads::Representation;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    project_id: String,
    attachment_id: String,
    expected_revision: Option<i64>,
    #[serde(default)]
    representation: Representation,
}

impl Metadata {
    fn parse(uri: &axum::http::Uri) -> Result<Self, Failure> {
        let Query(args) = Query::<Self>::try_from_uri(uri).map_err(|_| Failure::invalid())?;
        if args.representation != Representation::Metadata
            || !identifier_valid(&args.project_id)
            || !identifier_valid(&args.attachment_id)
        {
            return Err(Failure::invalid());
        }
        Ok(args)
    }
}

pub(super) async fn read(State(routes): State<Routes>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let caller = Caller::authenticate(&routes.commands.identity, &parts.headers).await?;
        let args = Metadata::parse(&parts.uri)?;
        let issuer = caller.issuer("attachment_read", false);
        let mut db = routes
            .commands
            .begin(&caller, &issuer, &args.project_id)
            .await?;
        let (attachment, etag) = routes
            .commands
            .objects
            .attachment(&mut db, &args.project_id, &issuer, &args.attachment_id)
            .await?;
        attachment.verify_revision(args.expected_revision)?;
        db.commit()
            .await
            .map_err(checklist_store_core::Error::from)?;
        let unchanged = matches_etag(&parts.headers, &etag)?;
        let mut response = if unchanged {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            routes.respond(&parts.extensions, Ok(json!({ "data": attachment })))
        };
        if unchanged || response.status().is_success() {
            response.headers_mut().insert(
                header::ETAG,
                HeaderValue::from_str(&etag).expect("ASCII revision and digest"),
            );
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-cache"),
            );
        }
        Ok(response)
    }
    .await;
    result.unwrap_or_else(|failure| routes.respond(&parts.extensions, Err(failure)))
}

fn matches_etag(headers: &HeaderMap, etag: &str) -> Result<bool, Failure> {
    Ok(
        scalar_header(headers, header::IF_NONE_MATCH.as_str())?.is_some_and(|values| {
            values
                .split(',')
                .map(str::trim)
                .any(|tag| tag.strip_prefix("W/").unwrap_or(tag) == etag)
        }),
    )
}
