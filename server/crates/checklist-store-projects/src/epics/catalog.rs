use super::*;

pub(super) struct Filter<'a> {
    text: &'a str,
    archived: Option<bool>,
}

impl<'a> Filter<'a> {
    pub(super) fn parse(args: &'a Value, owner: bool) -> Result<Option<Self>, Fault> {
        if !["projection", "text", "archived"]
            .iter()
            .any(|field| args.get(field).is_some())
            && args["include_archived"] != false
        {
            return Ok(None);
        }
        if !owner
            || args
                .get("projection")
                .is_some_and(|value| value != "summary")
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let text = args
            .get("text")
            .map(|v| string(v, 4000, true))
            .transpose()?
            .unwrap_or("")
            .trim();
        let archived = args.get("archived").map(bool_value).transpose()?;
        let includes_archived = args.get("include_archived").map(bool_value).transpose()?;
        if archived.is_some() && includes_archived.is_some() {
            return Err(Fault::code("INVALID_INPUT"));
        }
        Ok(Some(Self {
            text,
            archived: archived.or(includes_archived.filter(|include| !include)),
        }))
    }

    pub(super) async fn page(
        self,
        db: &mut PgConnection,
        project: &str,
        cursor: Option<&str>,
        limit: i64,
        state: &ReadState<'_>,
    ) -> CommandResult {
        let basis = catalog_basis(db, project, &self).await?;
        let binding = Digest::canonical(&(
            &state.binding,
            "epic-summary",
            project,
            self.text,
            self.archived,
            limit,
            &basis,
        ))?
        .to_string();
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let after = cursor
            .map(|value| open_page(value, &binding, now, state.key))
            .transpose()?
            .unwrap_or(0);
        let rows: Vec<(i64, Value)> = sqlx::query_as(concat!(include_str!("catalog_scope.sql"),
            "SELECT storage_order,data FROM scoped WHERE storage_order>$4 ORDER BY storage_order LIMIT $5"))
            .bind(project).bind(self.archived).bind(self.text).bind(after).bind(limit+1).fetch_all(db).await?;
        let mut groups = json!({"groups":rows.iter().take(limit as usize).map(|(_,data)| data).collect::<Vec<_>>()});
        if rows.len() > limit as usize {
            groups["next_cursor"] = json!(seal_page(
                rows[limit as usize - 1].0,
                &binding,
                now,
                state.key
            )?);
        }
        Ok(groups)
    }
}

async fn catalog_basis(
    db: &mut PgConnection,
    project: &str,
    filter: &Filter<'_>,
) -> Result<String, Error> {
    Ok(sqlx::query_scalar(concat!(include_str!("catalog_scope.sql"),
        "SELECT encode(sha256(convert_to(coalesce(string_agg(
            jsonb_build_array(storage_order,data)::text,E'\n' ORDER BY storage_order),''),'UTF8')),'hex') FROM scoped"))
        .bind(project).bind(filter.archived).bind(filter.text).fetch_one(db).await?)
}

fn bool_value(value: &Value) -> Result<bool, Fault> {
    value.as_bool().ok_or_else(|| Fault::code("INVALID_INPUT"))
}
