use super::*;
pub(super) async fn route(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    input: &Send,
    note: &mut Note<'_>,
    explicit: Option<&str>,
    state: Routing<'_>,
) -> Result<routing::Route, Fault> {
    if let Some(token) = input.mention_target.as_deref() {
        return route_prepared(db, work, note, explicit, token).await;
    }
    let Routing {
        protected,
        bounded_reply,
        tracked_reply,
        reply,
    } = state;
    if let Some(original) = reply.filter(|_| tracked_reply) {
        return expected_reply::tracked_reply_route(
            db,
            work,
            original,
            explicit,
            input.expected_reply_action.as_deref(),
        )
        .await;
    }
    if let Some(original) = reply.filter(|_| bounded_reply) {
        return reply_route(db, work, original, explicit, input.expects_reply).await;
    }
    if let Some(session) = explicit {
        let mut route = routing::Route::default();
        route.add(explicit_recipient(db, work.project, session, input).await?);
        return Ok(route);
    }
    if note.task.is_some() || note.triage.is_some() {
        let audience = if protected {
            Audience::All
        } else {
            note.audience.unwrap_or_default()
        };
        return routing::handlers(
            db,
            work.project,
            note.task,
            note.triage.filter(|_| note.task.is_none()),
            audience,
            work.actor.session.as_deref(),
        )
        .await;
    }
    Err(Fault::code("INVALID_INPUT"))
}

async fn route_prepared(
    db: &mut PgConnection,
    work: &Write<'_>,
    note: &mut Note<'_>,
    explicit: Option<&str>,
    token: &str,
) -> Result<routing::Route, Fault> {
    let prepared = mentions::consume(
        db,
        work,
        mentions::ConsumeInput {
            task: note.task,
            triage: note.triage,
            audience: note.audience,
            explicit,
            reply_to: note.reply_to,
            body: note.body,
            token,
        },
    )
    .await?;
    if !prepared.references.as_array().is_none_or(Vec::is_empty) {
        note.details["mentions"] = prepared.references;
        note.details["ordinary_routing"] = json!(if note.reply_to.is_some() {
            "tagged_reply"
        } else {
            "tagged_top_level"
        });
    }
    Ok(prepared.route)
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
