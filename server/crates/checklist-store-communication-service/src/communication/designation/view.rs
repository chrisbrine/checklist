//! CL-532: `service_info.caller.checklist_orchestrator`, what an active designation
//! adds beside the caller's project resolution. The resolution lists the projects
//! the caller's own grants select; the designation reaches every project, but only
//! for its few methods, each still limited by the home grant's capabilities.

use super::*;
use checklist_domain::communication::designation::DESIGNATED_METHODS;
use checklist_store_routing::designation::current_read;

/// The caller's current designation, or null for a session without one.
pub async fn designation_view(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
) -> Result<Value, Error> {
    let Some((designation, _)) = live(db, session, generation, None).await? else {
        return Ok(Value::Null);
    };
    let mut methods = Vec::new();
    for method in DESIGNATED_METHODS {
        // Acknowledgment also needs the home grant's inbox read.
        let needs: &[&str] = match method {
            "message_ack" => &["message_ack", "session_inbox"],
            _ => &[method],
        };
        let mut granted = true;
        for capability in needs {
            granted &= live(db, session, generation, Some(capability))
                .await?
                .is_some();
        }
        if granted {
            methods.push(method);
        }
    }
    let project_count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.projects")
        .fetch_one(&mut *db)
        .await?;
    Ok(json!({
        "designation_id": designation.id,
        "generation": designation.generation,
        "home_project_id": designation.home_project,
        "methods": methods,
        "project_count": project_count,
    }))
}

async fn live(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
    capability: Option<&str>,
) -> Result<Option<(Designation, routing::LiveSession)>, Error> {
    // A plain read of this snapshot: service_info fences nothing (review advice e212dfb6).
    current_read(db, session, generation, capability)
        .await
        .map_err(|fault| match fault {
            Fault::Store(error) => error,
            Fault::Rule(..) => Error::Unauthorized,
        })
}
