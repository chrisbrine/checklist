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

pub(super) async fn read(State(routes): State<Routes>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let caller = Caller::authenticate(&routes.commands.identity, &parts.headers).await?;
        let Query(args) =
            Query::<Metadata>::try_from_uri(&parts.uri).map_err(|_| Failure::invalid())?;
        if args.representation != Representation::Metadata
            || !identifier_valid(&args.project_id)
            || !identifier_valid(&args.attachment_id)
        {
            return Err(Failure::invalid());
        }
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
        let data =
            serde_json::to_value(attachment).map_err(|_| checklist_store_core::Error::Conflict)?;
        Ok(crate::base::http_reply::conditional_view_response(
            routes.project_response,
            &parts.extensions,
            &parts.headers,
            &data,
            Some(&etag),
        )?)
    }
    .await;
    result.unwrap_or_else(|failure| routes.respond(&parts.extensions, Err(failure)))
}
