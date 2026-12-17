use super::*;

pub(super) struct Captured {
    pub(super) query_key: String,
    pub(super) binding: String,
    pub(super) validator_base: String,
    pub(super) now: i64,
    pub(super) cursor: Option<TicketCursor>,
}

pub(super) async fn capture(
    db: &mut PgConnection,
    state: &ReadState<'_>,
    context: &QueryContext<'_>,
    project_revisions: &[ProjectRevision],
) -> Result<Captured, Fault> {
    let input = context.input;
    let view = input.view.as_ref();
    let locale = input.locale();
    let limit = input.limit();
    let ids = context.ids;
    let fields = context.fields;
    let query_input = &context.query_input;
    let (fence, event_count, retention_epoch, now, matcher, agents_rev): (
        i64,
        i64,
        i64,
        i64,
        String,
        String,
    ) = sqlx::query_as(include_str!("capture_fence.sql"))
        .bind(ids)
        .fetch_one(&mut *db)
        .await?;
    let query_key = Digest::canonical(&(
        &state.binding,
        ids,
        query_input,
        fields,
        limit,
        locale,
        &matcher,
        view,
        page_kind(input, fields),
    ))?
    .to_string();
    let binding =
        Digest::canonical(&(&query_key, fence, event_count, retention_epoch))?.to_string();
    let validator_base = Digest::canonical(&(
        &binding,
        event_count,
        &agents_rev,
        project_revisions,
        input.skip_facets(),
    ))?
    .to_string();
    let cursor = input
        .cursor
        .as_deref()
        .map(|token| TicketCursor::open(token, &binding, now, state.key))
        .transpose()?;
    Ok(Captured {
        query_key,
        binding,
        validator_base,
        now,
        cursor,
    })
}

/// The cursor family. A compact page binds its level, so named fields equal to the compact
/// set never continue its cursor (CL-639).
fn page_kind(input: &Input, fields: &BTreeSet<String>) -> &'static str {
    if input.http_summary.is_some() {
        "ticket-page-http-summary-v2"
    } else if input.fields.is_empty() && !fields.is_empty() {
        "ticket-page-compact-v2"
    } else {
        "ticket-page-v2"
    }
}
