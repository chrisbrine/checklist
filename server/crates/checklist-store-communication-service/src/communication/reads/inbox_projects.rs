use super::*;
type DesignationBinding = Option<(Uuid, i64)>;
pub(super) async fn designation(
    db: &mut PgConnection,
    caller: &Subject,
    designated: bool,
) -> Result<DesignationBinding, ReadError> {
    let session = caller.id.as_str();
    let designation = if designated {
        let current = checklist_store_routing::designation::current(
            db,
            session,
            Some(caller.generation),
            Some("session_inbox"),
        )
        .await?
        .ok_or(Error::Unauthorized)?;
        Some((current.0.id, current.1.grant_generation))
    } else {
        None
    };

    Ok(designation)
}
pub(super) async fn select(
    db: &mut PgConnection,
    caller: &Subject,
    explicit_project: Option<&str>,
    eligible_projects: &[String],
    designated: bool,
    designation: DesignationBinding,
) -> Result<Vec<String>, ReadError> {
    if let Some(project) = explicit_project {
        direct(db, caller, project, eligible_projects, designation).await
    } else if designated {
        designated_projects(db, caller, eligible_projects, designation).await
    } else {
        session_projects(db, caller, eligible_projects).await
    }
}
async fn direct(
    db: &mut PgConnection,
    caller: &Subject,
    project: &str,
    eligible_projects: &[String],
    designation: DesignationBinding,
) -> Result<Vec<String>, ReadError> {
    let session = caller.id.as_str();
    if !eligible_projects
        .iter()
        .any(|candidate| candidate == project)
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM checklist.deliveries
                 WHERE project_id=$1 AND recipient_session_id=$2 AND recipient_generation=$3
                   AND details->>'recipient_designation_id'=$4::uuid::text)",
        )
        .bind(project)
        .bind(session)
        .bind(caller.generation)
        .bind(designation.map(|d| d.0))
        .fetch_one(&mut *db)
        .await?
    {
        return Err(Error::Unauthorized.into());
    }
    Ok(vec![project.to_owned()])
}
async fn designated_projects(
    db: &mut PgConnection,
    caller: &Subject,
    eligible_projects: &[String],
    designation: DesignationBinding,
) -> Result<Vec<String>, ReadError> {
    let session = caller.id.as_str();
    let projects: Vec<String> = sqlx::query_scalar(
        "SELECT p.id::text FROM checklist.projects p
             WHERE p.id::text=ANY($1) OR EXISTS (
                 SELECT FROM checklist.deliveries d WHERE d.project_id=p.id
                   AND d.recipient_session_id=$2 AND d.recipient_generation=$3
                   AND d.details->>'recipient_designation_id'=$4::uuid::text)
             ORDER BY p.id COLLATE \"C\" LIMIT 2049",
    )
    .bind(eligible_projects)
    .bind(session)
    .bind(caller.generation)
    .bind(designation.map(|d| d.0))
    .fetch_all(&mut *db)
    .await?;
    if projects.len() > 2048 {
        return Err(inbox_too_large());
    }
    Ok(projects)
}
async fn session_projects(
    db: &mut PgConnection,
    caller: &Subject,
    eligible_projects: &[String],
) -> Result<Vec<String>, ReadError> {
    let session = caller.id.as_str();
    Ok(sqlx::query_scalar(
        "SELECT project_id::text FROM checklist.session_projects
             WHERE session_id=$1 AND project_id::text=ANY($2) AND status='active'
               AND generation=$3 ORDER BY inbox_ordinal",
    )
    .bind(session)
    .bind(eligible_projects)
    .bind(caller.generation)
    .fetch_all(&mut *db)
    .await?)
}
