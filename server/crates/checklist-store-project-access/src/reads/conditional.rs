//! Validator-first deterministic strong ETags for owner/agent project reads (CL-694 Part 2).

use super::*;
use checklist_domain::identity::Digest;

fn tags_match(header_value: &str, expected: &str) -> bool {
    !expected.is_empty()
        && expected != "*"
        && header_value
            .split(',')
            .map(str::trim)
            .any(|tag| tag != "*" && tag.strip_prefix("W/").unwrap_or(tag) == expected)
}

fn format_tag(rev: i64, input: &Value) -> Result<String, Error> {
    let digest = Digest::canonical(input)?;
    Ok(format!("\"{rev}-{digest}\""))
}

fn revision_tag(
    state: &ReadState<'_>,
    method: &str,
    project: &str,
    args: &Value,
    rev: i64,
) -> Result<String, Error> {
    format_tag(
        rev,
        &json!(["checklist-project-read-v2", &state.binding, method, project, args, rev]),
    )
}

fn projects_tag(
    state: &ReadState<'_>,
    args: &Value,
    rows: &[projects::ticket_page::ProjectRevision],
) -> Result<String, Error> {
    format_tag(
        1,
        &json!(["checklist-project-read-v2", &state.binding, "project_list", args, rows]),
    )
}

fn epics_tag(
    state: &ReadState<'_>,
    project: &str,
    args: &Value,
    max_seq: i64,
    event_count: i64,
) -> Result<String, Error> {
    format_tag(
        1,
        &json!([
            "checklist-project-read-v2",
            &state.binding,
            "epic_list",
            project,
            args,
            max_seq,
            event_count
        ]),
    )
}

async fn project_revision(
    db: &mut sqlx::PgConnection,
    sql: &'static str,
    project: &str,
) -> Result<i64, Error> {
    sqlx::query_scalar(sql)
        .bind(project)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
}

async fn precheck_revision(
    db: &mut sqlx::PgConnection,
    sql: &'static str,
    method: &str,
    project: &str,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<Option<String>, ReadError> {
    let rev = project_revision(db, sql, project).await?;
    Ok(Some(revision_tag(state, method, project, args, rev)?))
}

async fn precheck_projects(
    db: &mut sqlx::PgConnection,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<Option<String>, ReadError> {
    let ids: Vec<&str> = state.grants.iter().map(|(id, _)| id.as_str()).collect();
    let full = args["detail_level"] != "compact";
    let rows = projects::ticket_page::project_revisions(
        db,
        &ids,
        args["include_archived"] == true,
        full,
        state.owner && full,
    )
    .await?;
    Ok(Some(projects_tag(state, args, &rows)?))
}

async fn precheck_epics(
    db: &mut sqlx::PgConnection,
    project: &str,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<Option<String>, ReadError> {
    let (max_seq, event_count) = epics_fence(db, project).await?;
    Ok(Some(epics_tag(state, project, args, max_seq, event_count)?))
}

async fn precheck_candidate(
    db: &mut sqlx::PgConnection,
    read: Read<'_>,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<Option<String>, ReadError> {
    match read {
        Read::Taxonomy(project) if args.get("revision").is_none() => {
            precheck_revision(db, "SELECT taxonomy_revision::bigint FROM checklist.projects WHERE id=$1", "taxonomy_get", project, args, state).await
        }
        Read::Policy(project) if args.get("revision").is_none() && args.get("task_id").is_none() => {
            precheck_revision(db, "SELECT policy_revision::bigint FROM checklist.projects WHERE id=$1", "policy_get", project, args, state).await
        }
        Read::Projects => precheck_projects(db, args, state).await,
        Read::Epics(project) if args.get("cursor").is_none() => precheck_epics(db, project, args, state).await,
        _ => Ok(None),
    }
}

pub(super) async fn precheck(
    db: &mut sqlx::PgConnection,
    read: Read<'_>,
    args: &Value,
    state: &ReadState<'_>,
    if_none_match: Option<&str>,
) -> Result<Option<String>, ReadError> {
    let Some(header) = if_none_match.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let candidate = precheck_candidate(db, read, args, state).await?;
    Ok(candidate.filter(|tag| tags_match(header, tag)))
}

async fn epics_fence(db: &mut sqlx::PgConnection, project: &str) -> Result<(i64, i64), Error> {
    Ok(sqlx::query_as(
        "SELECT COALESCE(max(max_seq), 0), COALESCE(sum(event_count)::bigint, 0)
         FROM checklist.event_fence_counters
         WHERE project_id=$1 AND project_id<>''
           AND family=ANY('{task,ticket,epic,group,project,status,import_receipt}'::text[])",
    )
    .bind(project)
    .fetch_one(db)
    .await?)
}

pub(super) async fn compute_etag(
    db: &mut sqlx::PgConnection,
    read: Read<'_>,
    args: &Value,
    state: &ReadState<'_>,
    result: &Value,
    content: Option<&str>,
) -> Result<String, Error> {
    match read {
        Read::Taxonomy(project) if args.get("revision").is_none() => {
            revision_tag(state, "taxonomy_get", project, args, result["revision"].as_i64().unwrap_or(1))
        }
        Read::Policy(project) if args.get("revision").is_none() && args.get("task_id").is_none() => {
            revision_tag(state, "policy_get", project, args, result["revision"].as_i64().unwrap_or(1))
        }
        Read::Projects => {
            let slice = result["projects"].as_array().map_or(&[][..], Vec::as_slice);
            let rows = projects::ticket_page::revisions_from_projects(slice, args["detail_level"] != "compact");
            projects_tag(state, args, &rows)
        }
        Read::Epics(project) if args.get("cursor").is_none() && result.get("next_cursor").is_none() => {
            let (max_seq, event_count) = epics_fence(db, project).await?;
            epics_tag(state, project, args, max_seq, event_count)
        }
        _ => projects::resource_etag(&state.binding, read.method(), read.project(), args, result, content),
    }
}
