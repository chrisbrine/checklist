use super::*;
pub(super) async fn route(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    input: &Send,
    note: &mut Note<'_>,
    explicit: Option<&str>,
    state: Routing<'_>,
) -> Result<routing::Route, Fault> {
    let Routing {
        protected,
        bounded_reply,
        reply,
    } = state;
    let project = work.project;
    let body = note.body;
    let mut route = routing::Route::default();
    if let Some(token) = input.mention_target.as_deref() {
        let task = note.task.ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        let prepared = mentions::consume(db, work, task, note.reply_to, body, token).await?;
        note.details["mentions"] = prepared.references;
        note.details["ordinary_routing"] = json!(if note.reply_to.is_some() {
            "tagged_reply"
        } else {
            "tagged_top_level"
        });
        route = prepared.route;
    } else if let Some(original) = reply.filter(|_| bounded_reply) {
        route = reply_route(db, work, original, explicit, input.expects_reply).await?;
    } else if let Some(session) = explicit {
        route.add(explicit_recipient(db, project, session, input).await?);
    } else if note.task.is_some() || note.triage.is_some() {
        route = routing::handlers(
            db,
            project,
            note.task,
            note.triage.filter(|_| note.task.is_none()),
            if protected {
                Audience::All
            } else {
                note.audience.unwrap_or_default()
            },
            work.actor.session.as_deref(),
        )
        .await?;
    } else {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(route)
}
async fn explicit_recipient(
    db: &mut PgConnection,
    project: &str,
    session: &str,
    input: &Send,
) -> Result<routing::Target, Fault> {
    let expected = input
        .expected_recipient_generation
        .as_ref()
        .map(|s| positive_string(&json!(s)))
        .transpose()?;
    let current = routing::recipient(db, project, session)
        .await?
        .ok_or_else(|| {
            Fault::code(if expected.is_some() {
                "RECIPIENT_CHANGED"
            } else {
                "FORBIDDEN"
            })
        })?;
    if expected.is_some_and(|expected| expected != current.generation) {
        return Err(Fault::code("RECIPIENT_CHANGED"));
    }
    Ok(current.target("recipient", None))
}
