use super::*;
use axum::extract::{Path, Query};
use checklist_domain::identity::Audience;
use checklist_store_owner_service::owner_settings_slice::{View, owner_view};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadArgs {
    revision: Option<i64>,
}

pub(super) async fn read(
    State(routes): State<Routes>,
    Path(project): Path<String>,
    query: Result<Query<ReadArgs>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let result = async {
        let Query(args) = query.map_err(|_| Error::InvalidInput)?;
        if !identifier_valid(&project) {
            return Err(Error::InvalidInput.into());
        }
        let access = bearer(&parts.headers)?;
        let conditional = field(&parts.headers, "if-none-match")?;
        let view = if routes.extended && access.starts_with("owner.access.") {
            read_owner_settings(&routes.identity, access, &project).await?
        } else {
            settings::read(&routes.identity, access, &project).await?
        };
        if let Some(details) = view.missing_revision(args.revision) {
            return Ok(refusal(
                routes.project,
                &parts.extensions,
                StatusCode::NOT_FOUND,
                ("NOT_FOUND", details),
                None,
                "unknown",
            ));
        }
        Ok(view_response(&routes, &parts.extensions, conditional, view))
    }
    .await;
    result.unwrap_or_else(|error| auth_error(routes.project, &parts.extensions, error, None, false))
}

fn view_response(
    routes: &Routes,
    extensions: &Extensions,
    conditional: Option<&str>,
    view: View,
) -> Response {
    let mut response = if conditional.is_some_and(|tags| {
        tags.split(',')
            .map(str::trim)
            .any(|tag| tag.strip_prefix("W/").unwrap_or(tag) == view.etag)
    }) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let data = if routes.extended {
            view.projection()
        } else {
            json!(view.data)
        };
        (routes.project)(extensions, &json!({"data":data}))
    };
    if response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED {
        response.headers_mut().insert(
            header::ETAG,
            HeaderValue::from_str(&view.etag).expect("ASCII settings tag"),
        );
        cache_control(&mut response, "private, no-cache");
    }
    response
}

async fn read_owner_settings(
    identity: &IdentityService,
    access: &str,
    project: &str,
) -> Result<View, AuthError> {
    let (mut tx, subject) = identity.scoped_snapshot(access, Audience::Owner).await?;
    let settings = owner_view(&mut tx, project, subject.issuer_id())
        .await
        .map_err(|error| match error {
            Error::NotFound => Error::Unauthorized,
            other => other,
        })?;
    tx.commit().await.map_err(Error::from)?;
    Ok(settings)
}
