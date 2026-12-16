use super::*;
use checklist_store_cursors::{open_page, seal_page};

pub(super) fn validator(input: &Input, page: &SearchPage) -> String {
    if input.http_summary.is_some() && (input.owner_view() || page.more || page.previous.is_some())
    {
        // Refresh cached tokens well before their 24-hour lifetime expires.
        return format!("{}:{}", page.binding, page.now.div_euclid(3600));
    }
    page.binding.clone()
}

pub(super) async fn input(db: &mut PgConnection, input: &Input) -> Result<Value, Fault> {
    let view = input.view.as_ref();
    let query = input.query();
    let keys: Option<Vec<String>> = match input.keys.as_ref() {
        Some(keys) => Some(
            sqlx::query_scalar(
                "SELECT DISTINCT casefold(k COLLATE \"pg_unicode_fast\") AS key
            FROM unnest($1::text[]) k ORDER BY key",
            )
            .bind(keys)
            .fetch_all(&mut *db)
            .await?,
        ),
        None => None,
    };
    let surface = input.surface();
    let mut query_input = json!({
        "surface":surface,"text":query,"archived":input.archived,"status_ids":input.status_ids,
        "status_filter":view.map_or("all",|v|v.status_filter.as_str()),"tag_filter":view.map_or("all",|v|v.tag_filter.as_str()),
        "group_by":view.map_or("none",|v|v.group_by.as_str()),"order_by":view.map_or("manual",|v|v.order_by.as_str()),
        "view_tags":view.and_then(|v|v.tag_ids.as_deref()).unwrap_or(&[]),"tag_mode":view.and_then(|v|v.tag_mode.as_deref()).unwrap_or("any"),
        "planned":view.and_then(|v|v.planned_assignee.as_deref()).unwrap_or("all"),"actual":view.and_then(|v|v.actual_assignee.as_deref()).unwrap_or("all"),
        "view_epic":view.and_then(|v|v.epic_id.as_deref()).unwrap_or("all"),"view_triage":view.and_then(|v|v.triage_id.as_deref()).unwrap_or("all"),
    });
    for (name, value) in [
        ("epic_id", input.epic_id.as_ref()),
        ("triage_id", input.triage_id.as_ref()),
    ] {
        if let Some(value) = value {
            query_input[name] = json!(value);
        }
    }
    if let Some(keys) = keys {
        query_input["keys"] = json!(keys);
    }
    Ok(query_input)
}
pub(super) async fn read(
    db: &mut PgConnection,
    state: &ReadState<'_>,
    context: &QueryContext<'_>,
) -> Result<SearchPage, Fault> {
    let input = context.input;
    let query = input.query();
    let limit = input.limit();
    let Captured {
        query_key,
        binding,
        now,
        offset,
    } = capture(db, state, context).await?;
    let pattern = pattern(query);
    let Window {
        scoped,
        matched,
        window,
        search_fits,
    } = read_window(db, context, offset, &pattern).await?;
    if !search_fits {
        return Err(Fault::code("RESULT_TOO_LARGE"));
    }
    let mut units: Vec<Unit> = serde_json::from_value(window).map_err(|_| Error::Conflict)?;
    let more = units.len() > limit as usize;
    units.truncate(limit as usize);
    let (next, previous) = (
        more.then(|| seal_page(offset + limit, &binding, now, state.key))
            .transpose()?,
        (offset > 0)
            .then(|| seal_page((offset - limit).max(0), &binding, now, state.key))
            .transpose()?,
    );
    Ok(SearchPage {
        scoped,
        matched,
        units,
        more,
        next,
        previous,
        binding,
        query_key,
        now,
        pattern,
    })
}
pub(super) fn pattern(text: &str) -> String {
    let mut pattern = String::from("%");
    for ch in text.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

struct Captured {
    query_key: String,
    binding: String,
    now: i64,
    offset: i64,
}
async fn capture(
    db: &mut PgConnection,
    state: &ReadState<'_>,
    context: &QueryContext<'_>,
) -> Result<Captured, Fault> {
    let input = context.input;
    let view = input.view.as_ref();
    let locale = input.locale();
    let limit = input.limit();
    let ids = context.ids;
    let fields = context.fields;
    let query_input = &context.query_input;
    let (fence, retention_epoch, now, matcher):(i64,i64,i64,String)=sqlx::query_as("SELECT GREATEST(
        COALESCE((SELECT max(seq) FROM unnest($1::text[]) AS coverage(id)
            CROSS JOIN LATERAL (SELECT seq FROM checklist.events WHERE project_id=coverage.id ORDER BY seq DESC LIMIT 1) e),0),
        COALESCE((SELECT seq FROM checklist.events WHERE project_id IS NULL ORDER BY seq DESC LIMIT 1),0)),
        event_window_epoch,extract(epoch from statement_timestamp())::bigint,
        COALESCE(pg_collation_actual_version('checklist.ticket_search_default'::regcollation),'unknown')
        FROM checklist.installation WHERE singleton")
        .bind(ids).fetch_one(&mut *db).await?;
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
    let binding = Digest::canonical(&(&query_key, fence, retention_epoch))?.to_string();
    let offset = input
        .cursor
        .as_deref()
        .map(|token| open_page(token, &binding, now, state.key))
        .transpose()?
        .unwrap_or(0);
    Ok(Captured {
        query_key,
        binding,
        now,
        offset,
    })
}
/// The cursor family. A compact page binds its level, so named fields equal to the compact
/// set never continue its cursor (CL-639).
fn page_kind(input: &Input, fields: &BTreeSet<String>) -> &'static str {
    if input.http_summary.is_some() {
        "ticket-page-http-summary-v1"
    } else if input.fields.is_empty() && !fields.is_empty() {
        "ticket-page-compact-v1"
    } else {
        "ticket-page-v1"
    }
}

async fn read_window(
    db: &mut PgConnection,
    context: &QueryContext<'_>,
    offset: i64,
    pattern: &str,
) -> Result<Window, Error> {
    let input = context.input;
    let ids = context.ids;
    let query_input = &context.query_input;
    let locale = input.locale();
    let owner_view = input.owner_view();
    let limit = input.limit();
    let include_triages = owner_view && matches!(input.surface(), "tickets" | "archived");
    let window = sqlx::query_as(include_str!("../ticket_window.sql"))
        .bind(ids)
        .bind(query_input)
        .bind(pattern)
        .bind(locale)
        .bind(owner_view)
        .bind(include_triages)
        .bind(offset)
        .bind(limit + 1)
        .fetch_one(&mut *db)
        .await?;
    Ok(window)
}

#[cfg(test)]
mod validator_tests {
    use super::*;

    #[test]
    fn http_cursor_page_validator_rotates_without_changing_cursor_binding() {
        let input = Input {
            http_summary: Some(String::new()),
            ..Input::default()
        };
        let mut page = SearchPage {
            scoped: 2,
            matched: 2,
            units: vec![],
            more: true,
            next: Some("next".into()),
            previous: None,
            binding: "scope-query-fence".into(),
            query_key: "scope-query".into(),
            now: 3600,
            pattern: String::new(),
        };
        let original = validator(&input, &page);
        page.now = 7199;
        assert_eq!(validator(&input, &page), original);
        page.now = 7200;
        assert_ne!(validator(&input, &page), original);
        assert_eq!(validator(&Input::default(), &page), page.binding);
        page.more = false;
        page.next = None;
        assert_eq!(validator(&input, &page), page.binding);
    }
}
