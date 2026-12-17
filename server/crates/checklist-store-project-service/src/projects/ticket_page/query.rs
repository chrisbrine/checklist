use super::*;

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
    if let Some(ids) = input.ids.as_ref() {
        query_input["ids"] = json!(ids);
    }
    Ok(query_input)
}

pub(super) async fn read(
    db: &mut PgConnection,
    state: &ReadState<'_>,
    context: &QueryContext<'_>,
) -> Result<SearchPage, Fault> {
    let input = context.input;
    let captured = capture(db, state, context).await?;
    let pattern = pattern(input.query());
    if let Some(task_ids) = input.ids.as_deref() {
        return read_delta_page(db, context, captured, task_ids, pattern).await;
    }
    let limit = input.limit() as usize;
    let backward = captured.cursor.as_ref().is_some_and(|c| c.backward);
    let (scoped, matched, mut keyed) =
        fetch_keyed(db, context, captured.cursor.as_ref(), &pattern).await?;
    let has_extra = keyed.len() > limit;
    keyed.truncate(limit);
    if backward {
        keyed.reverse();
    }
    let (more, next, previous) = seal_edges(&keyed, &captured, state.key, has_extra, backward)?;
    let units = keyed.into_iter().map(KeyedUnit::into_unit).collect();
    Ok(SearchPage {
        scoped,
        matched,
        units,
        more,
        next,
        previous,
        binding: captured.binding,
        query_key: captured.query_key,
        now: captured.now,
        pattern,
    })
}

async fn read_delta_page(
    db: &mut PgConnection,
    context: &QueryContext<'_>,
    captured: Captured,
    task_ids: &[String],
    pattern: String,
) -> Result<SearchPage, Fault> {
    let input = context.input;
    let (scoped, keyed) = fast::read_delta(
        db,
        context.ids,
        task_ids,
        input.surface(),
        input.owner_view(),
        input.archived,
    )
    .await?;
    let matched = keyed.len() as i64;
    let units = keyed.into_iter().map(KeyedUnit::into_unit).collect();
    Ok(SearchPage {
        scoped: scoped.max(matched),
        matched,
        units,
        more: false,
        next: None,
        previous: None,
        binding: captured.binding,
        query_key: captured.query_key,
        now: captured.now,
        pattern,
    })
}

async fn fetch_keyed(
    db: &mut PgConnection,
    context: &QueryContext<'_>,
    cursor: Option<&TicketCursor>,
    pattern: &str,
) -> Result<(i64, i64, Vec<KeyedUnit>), Fault> {
    let input = context.input;
    let fetch = input.limit() + 1;
    if counts::uses_fast_worker(input) {
        let fast = fast::read_worker(db, context.ids, input.archived, cursor, fetch).await?;
        return Ok((fast.scoped, fast.matched, fast.units));
    }
    if counts::uses_fast_board(input) {
        let include_triages = matches!(input.surface(), "tickets" | "archived");
        let fast = fast::read_board(
            db,
            context.ids,
            input.surface(),
            include_triages,
            cursor,
            fetch,
        )
        .await?;
        return Ok((fast.scoped, fast.matched, fast.units));
    }
    let Window {
        scoped,
        matched,
        window,
        search_fits,
    } = read_window(db, context, cursor, pattern).await?;
    if !search_fits {
        return Err(Fault::code("RESULT_TOO_LARGE"));
    }
    let keyed: Vec<KeyedUnit> = serde_json::from_value(window).map_err(|_| Error::Conflict)?;
    Ok((scoped, matched, keyed))
}

fn seal_edges(
    keyed: &[KeyedUnit],
    captured: &Captured,
    key: &[u8],
    has_extra: bool,
    backward: bool,
) -> Result<(bool, Option<String>, Option<String>), Fault> {
    let has_prev = if backward {
        has_extra
    } else {
        captured.cursor.is_some() && !keyed.is_empty()
    };
    let more = if backward {
        !keyed.is_empty()
    } else {
        has_extra
    };
    let next = if more {
        keyed
            .last()
            .map(|u| {
                u.cursor
                    .with_backward(false)
                    .seal(&captured.binding, captured.now, key)
            })
            .transpose()?
    } else {
        None
    };
    let previous = if has_prev {
        keyed
            .first()
            .map(|u| {
                u.cursor
                    .with_backward(true)
                    .seal(&captured.binding, captured.now, key)
            })
            .transpose()?
    } else {
        None
    };
    Ok((more, next, previous))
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
    cursor: Option<TicketCursor>,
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
    let (fence, retention_epoch, now, matcher): (i64, i64, i64, String) =
        sqlx::query_as(include_str!("capture_fence.sql"))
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
    let binding = Digest::canonical(&(&query_key, fence, retention_epoch))?.to_string();
    let cursor = input
        .cursor
        .as_deref()
        .map(|token| TicketCursor::open(token, &binding, now, state.key))
        .transpose()?;
    Ok(Captured {
        query_key,
        binding,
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

async fn read_window(
    db: &mut PgConnection,
    context: &QueryContext<'_>,
    cursor: Option<&TicketCursor>,
    pattern: &str,
) -> Result<Window, Error> {
    let input = context.input;
    let ids = context.ids;
    let query_input = &context.query_input;
    let locale = input.locale();
    let owner_view = input.owner_view();
    let limit = input.limit();
    let include_triages = owner_view && matches!(input.surface(), "tickets" | "archived");
    let cursor_val = cursor
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| Error::Conflict)?;
    let backward = cursor.is_some_and(|c| c.backward);
    let window = sqlx::query_as(include_str!("../ticket_window.sql"))
        .bind(ids)
        .bind(query_input)
        .bind(pattern)
        .bind(locale)
        .bind(owner_view)
        .bind(include_triages)
        .bind(cursor_val)
        .bind(backward)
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
