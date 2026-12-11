use super::{Caller, Failure, Routes, append_transfer};
use axum::{
    extract::{Path, Query, Request, State},
    response::Response,
};
use checklist_domain::identity::{Digest, identifier_valid};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

mod grant;

pub const PROJECT_ICON_LEASE_PATH: &str = checklist_domain::browser_media::ICON_LEASE;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    object_id: Uuid,
    object_version: i64,
    sha256: Digest,
}

pub(super) async fn lease(
    State(routes): State<Routes>,
    Path(project): Path<String>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let caller = Caller::authenticate(&routes.commands.identity, &parts.headers).await?;
        let Query(selection) =
            Query::<Selection>::try_from_uri(&parts.uri).map_err(|_| Failure::invalid())?;
        if !identifier_valid(&project) {
            return Err(Failure::invalid());
        }
        let issuer = caller.issuer("project_list", false);
        let mut db = routes.commands.begin(&caller, &issuer, &project).await?;
        let (size, transfer) = grant::mint(
            &routes.commands.objects,
            &mut db,
            &project,
            &issuer,
            &selection,
        )
        .await?;
        db.commit()
            .await
            .map_err(checklist_store_core::Error::from)?;
        let mut data = json!({
            "project_id": project,
            "object_id": selection.object_id,
            "object_version": selection.object_version,
            "sha256": selection.sha256,
            "size": size,
        });
        append_transfer(&mut data, Some(transfer));
        Ok(json!({"data":data}))
    }
    .await;
    routes.respond(&parts.extensions, result)
}
