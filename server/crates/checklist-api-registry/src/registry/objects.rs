use super::Registry;
use axum::{
    Router,
    body::to_bytes,
    extract::{Path, Query, Request, State},
    http::StatusCode,
    response::Response,
    routing::{get, post},
};
use checklist_api_registry_core::{Input, bearer, single, typed_query};
use checklist_object_operations::portable_read::PartRequest;
use checklist_object_recovery::cleanup::Filter;
use checklist_store_core::Error;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) const SCHEDULE: &str = "/v1/projects/{project_id}/objects/clear-schedule";
pub(super) const APPLY: &str =
    "/v1/projects/{project_id}/objects/clear-schedule/{schedule_id}/apply";
pub(super) const RESULT: &str = "/v1/projects/{project_id}/objects/clear-schedule/results/{job_id}";
pub(super) const EXPORT: &str = "/v1/backups/{backup_id}/export";
pub(super) const PART: &str = "/v1/projects/{project_id}/exports/{export_id}/parts/{part_id}";

pub(super) fn router(registry: Registry) -> Router {
    Router::new()
        .route(SCHEDULE, get(schedule))
        .route(APPLY, post(apply))
        .route(RESULT, get(result_page))
        .route(EXPORT, post(export))
        .route(PART, get(part))
        .with_state(registry)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Schedule {
    ticket_id: Option<String>,
    kind: Option<String>,
    due_before: Option<String>,
    limit: Option<i32>,
    cursor: Option<String>,
}

async fn schedule(
    State(registry): State<Registry>,
    Path(project): Path<String>,
    query: Result<Query<Schedule>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let query = match typed_query(query) {
        Ok(value) => value,
        Err(error) => return registry.core.reject(request.extensions(), error.into()),
    };

    let (parts, _) = request.into_parts();
    let ext = &parts.extensions;
    let Some(service) = &registry.object_retention else {
        return registry.core.reject(ext, Error::Fenced.into());
    };
    let access = match bearer(&parts.headers) {
        Ok(value) => value,
        Err(error) => return registry.core.reject(ext, error),
    };
    let page = if let Some(cursor) = query.cursor {
        if query.ticket_id.is_some() || query.kind.is_some() || query.due_before.is_some() {
            return registry.core.reject(ext, Error::InvalidInput.into());
        }
        service.page(access, &project, &cursor, query.limit).await
    } else {
        let Ok(filter) = serde_json::from_value::<Filter>(json!({
            "ticket_id":query.ticket_id,"kind":query.kind,"due_before":query.due_before,
        })) else {
            return registry.core.reject(ext, Error::InvalidInput.into());
        };
        match service.create(access, &project, &filter, query.limit).await {
            Ok(page) => Ok(page),
            Err(checklist_api_objects::object_retention::CreateError::Authentication(error)) => {
                Err(error)
            }
            Err(error) => {
                let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::CONFLICT);
                return registry.core.fail(
                    ext,
                    status,
                    error.code(),
                    error.details().unwrap_or(json!({})),
                );
            }
        }
    };
    match page {
        Ok(page) => registry
            .core
            .json(ext, &json!({"data":page}), StatusCode::OK),
        Err(error) => registry.core.reject(ext, error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultPage {
    ordinal: Option<i64>,
    limit: Option<i32>,
}

async fn result_page(
    State(registry): State<Registry>,
    Path((project, job)): Path<(String, Uuid)>,
    query: Result<Query<ResultPage>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let query = match typed_query(query) {
        Ok(value) => value,
        Err(error) => return registry.core.reject(request.extensions(), error.into()),
    };

    let (parts, _) = request.into_parts();
    let result = async {
        let routes = registry.object_retention.as_ref().ok_or(Error::Fenced)?;
        routes
            .result(
                bearer(&parts.headers)?,
                &project,
                job,
                query.ordinal.unwrap_or(0),
                query.limit,
            )
            .await
    }
    .await;
    match result {
        Ok(data) => registry
            .core
            .json(&parts.extensions, &json!({"data":data}), StatusCode::OK),
        Err(error) => registry.core.reject(&parts.extensions, error),
    }
}

async fn apply(
    State(registry): State<Registry>,
    Path((project, schedule)): Path<(String, Uuid)>,
    request: Request,
) -> Response {
    write(
        registry,
        request,
        Some(project),
        ("schedule_id", schedule),
        checklist_api_objects::object_retention::CLEAR_APPLY,
    )
    .await
}

async fn export(
    State(registry): State<Registry>,
    Path(backup): Path<Uuid>,
    request: Request,
) -> Response {
    write(
        registry,
        request,
        None,
        ("backup_id", backup),
        checklist_api_objects::object_retention::BACKUP_EXPORT,
    )
    .await
}

async fn write(
    registry: Registry,
    request: Request,
    project: Option<String>,
    locator: (&str, Uuid),
    method: &'static str,
) -> Response {
    let (parts, body) = request.into_parts();
    let result = async {
        if parts.uri.query().is_some()
            || single(&parts.headers, "content-type")?
                .and_then(|value| value.split(';').next())
                .map(str::trim)
                != Some("application/json")
        {
            return Err(Error::InvalidInput.into());
        }
        let service = registry.object_retention.as_ref().ok_or(Error::Fenced)?;
        let access = bearer(&parts.headers)?;
        let raw = to_bytes(body, 16 * 1024)
            .await
            .map_err(|_| Error::InvalidInput)?;
        let input = Input::decode(method, &raw, &parts.headers)?;
        if let (Some(path), Some(body)) = (&project, &input.project)
            && path != body
        {
            return Err(Error::InvalidInput.into());
        }
        let project = project.or(input.project).ok_or(Error::InvalidInput)?;
        let mut args = input.args;
        let path_value = json!(locator.1);
        if args.get(locator.0).is_some_and(|id| id != &path_value) {
            return Err(Error::InvalidInput.into());
        }
        args[locator.0] = path_value;
        let (admission, signature) =
            checklist_api_registry_core::mutation_headers(&parts.headers)?;
        let mutation =
            checklist_api_registry_core::build_mutation(&input.id, admission, signature.as_ref());
        if method == checklist_api_objects::object_retention::CLEAR_APPLY {
            service.apply(access, &project, &args, mutation).await
        } else {
            service.export(access, &project, &args, mutation).await
        }
    }
    .await;
    match result {
        Ok(receipt) => registry
            .core
            .receipt_response(&parts.extensions, receipt, true, None),
        Err(error) => registry.core.reject(&parts.extensions, error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    manifest_sha256: String,
}

async fn part(
    State(registry): State<Registry>,
    Path((project, export, part)): Path<(String, Uuid, Uuid)>,
    query: Result<Query<Part>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Response {
    let query = match typed_query(query) {
        Ok(value) => value,
        Err(error) => return registry.core.reject(request.extensions(), error.into()),
    };

    let (parts, _) = request.into_parts();
    let result = async {
        let service = registry.object_retention.as_ref().ok_or(Error::Fenced)?;
        let part = service
            .part(
                bearer(&parts.headers)?,
                &project,
                &PartRequest {
                    export_id: export,
                    part_id: part,
                    manifest_sha256: query.manifest_sha256,
                },
            )
            .await?;
        let headers = part
            .signed
            .headers
            .iter()
            .map(|(name, value)| {
                value
                    .to_str()
                    .map(|value| (name.as_str().into(), json!(value)))
                    .map_err(|_| Error::Conflict)
            })
            .collect::<Result<serde_json::Map<String, Value>, Error>>()?;
        Ok(
            json!({"object_id":part.object_id,"size":part.size,"sha256":part.sha256,
            "expires_at":part.expires_at,"url":part.signed.url.as_str(),"headers":headers}),
        )
    }
    .await;
    match result {
        Ok(data) => registry
            .core
            .json(&parts.extensions, &json!({"data":data}), StatusCode::OK),
        Err(error) => registry.core.reject(&parts.extensions, error),
    }
}

#[cfg(test)]
mod query_rejection_tests;
