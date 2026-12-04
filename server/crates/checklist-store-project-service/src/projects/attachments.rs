use super::{Fault, ReadState};
use checklist_domain::identity::{Digest, identifier_valid};
use checklist_store_core::Error;
use checklist_store_cursors::{open_page, seal_page};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Input {
    cursor: Option<String>,
    limit: Option<i64>,
}

impl Input {
    fn parse(project: &str, ticket: &str, args: &Value) -> Result<Self, Fault> {
        let input: Self = serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)?;
        if !identifier_valid(project)
            || !identifier_valid(ticket)
            || input.limit.is_some_and(|limit| !(1..=200).contains(&limit))
        {
            return Err(Error::InvalidInput.into());
        }
        Ok(input)
    }

    fn limit(&self) -> i64 {
        self.limit.unwrap_or(200)
    }
}

pub(super) async fn page(
    db: &mut PgConnection,
    project: &str,
    ticket: &str,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<Value, Fault> {
    let input = Input::parse(project, ticket, args)?;
    let visible: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.tickets
         WHERE project_id=$1 AND id=$2 AND NOT purged AND NOT trashed)",
    )
    .bind(project)
    .bind(ticket)
    .fetch_one(&mut *db)
    .await?;
    if !visible {
        return Err(Error::NotFound.into());
    }
    let (manifest, total, now): (String, i64, i64) = sqlx::query_as(
        "SELECT encode(sha256(convert_to(COALESCE(string_agg(ROW(a,EXISTS(
           SELECT 1 FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
           WHERE r.project_id=a.project_id AND r.ticket_id=a.task_id AND r.ref_kind='attachment'
             AND r.ref_id=a.id AND r.representation='preview' AND r.active AND o.state='available'
         ))::text,'' ORDER BY a.id),''),'UTF8')),'hex'),
         count(*),extract(epoch FROM statement_timestamp())::bigint
         FROM checklist.attachments a WHERE a.project_id=$1 AND a.task_id=$2 AND NOT a.unlinked",
    )
    .bind(project)
    .bind(ticket)
    .fetch_one(&mut *db)
    .await?;
    let binding = binding(state, project, ticket, input.limit(), &manifest)?;
    let offset = input
        .cursor
        .as_deref()
        .map(|token| open_page(token, &binding, now, state.key))
        .transpose()?
        .unwrap_or(0);
    let mut rows: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_strip_nulls(jsonb_build_object(
         'id',a.id,'project_id',a.project_id,'task_id',a.task_id,'artifact_id',a.artifact_id,
         'revision',a.revision,'name',a.name,'mode',a.mode,'availability',a.availability,
         'size',a.size,'sha256',encode(a.sha256,'hex'),'keep_original',a.keep_original,'unlinked',a.unlinked,
         'preview_available',EXISTS(
           SELECT 1 FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
           WHERE r.project_id=a.project_id AND r.ticket_id=a.task_id AND r.ref_kind='attachment'
             AND r.ref_id=a.id AND r.representation='preview' AND r.active AND o.state='available'),
         'description',a.details->>'description','author',a.details->>'author','origin',a.details->>'origin'))
         FROM checklist.attachments a
         WHERE a.project_id=$1 AND a.task_id=$2 AND NOT a.unlinked
         ORDER BY a.id LIMIT $3 OFFSET $4",
    ).bind(project).bind(ticket).bind(input.limit() + 1).bind(offset)
    .fetch_all(&mut *db).await?;
    let more = rows.len() > input.limit() as usize;
    rows.truncate(input.limit() as usize);
    let next = more
        .then(|| seal_page(offset + input.limit(), &binding, now, state.key))
        .transpose()?;
    Ok(json!({"attachments":rows,"total":total,"has_more":more,"next_cursor":next}))
}

fn binding(
    state: &ReadState<'_>,
    project: &str,
    ticket: &str,
    limit: i64,
    manifest: &str,
) -> Result<String, Error> {
    Ok(Digest::canonical(&(
        "attachment-list-v1",
        &state.binding,
        project,
        ticket,
        limit,
        manifest,
    ))?
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_page_input_is_bounded_and_does_not_accept_byte_or_scope_overrides() {
        for limit in [1, 200] {
            assert!(Input::parse("project", "ticket", &json!({"limit":limit})).is_ok());
        }
        for args in [
            json!({"limit":0}),
            json!({"limit":201}),
            json!({"limit":"1"}),
            json!({"attachment_id":"other"}),
            json!({"path":"local"}),
            json!({"project_id":"other"}),
        ] {
            assert!(Input::parse("project", "ticket", &args).is_err());
        }
        assert!(Input::parse("", "ticket", &json!({})).is_err());
        assert!(Input::parse("project", "", &json!({})).is_err());
    }

    #[test]
    fn attachment_cursors_bind_reader_grants_store_ticket_limit_and_metadata() {
        let key = [7; 32];
        let mut state = ReadState {
            owner: false,
            grants: &[],
            binding: json!(["store", "reader", 1]),
            key: &key,
        };
        let first = binding(&state, "project", "ticket", 1, "rows").unwrap();
        let token = seal_page(1, &first, 100, &key).unwrap();
        assert_eq!(open_page(&token, &first, 100, &key).unwrap(), 1);
        for changed in [
            binding(&state, "other", "ticket", 1, "rows").unwrap(),
            binding(&state, "project", "other", 1, "rows").unwrap(),
            binding(&state, "project", "ticket", 2, "rows").unwrap(),
            binding(&state, "project", "ticket", 1, "changed").unwrap(),
        ] {
            assert!(open_page(&token, &changed, 100, &key).is_err());
        }
        state.binding = json!(["store", "reader", 2]);
        assert!(
            open_page(
                &token,
                &binding(&state, "project", "ticket", 1, "rows").unwrap(),
                100,
                &key
            )
            .is_err()
        );
        state.binding = json!(["other-store", "reader", 1]);
        assert!(
            open_page(
                &token,
                &binding(&state, "project", "ticket", 1, "rows").unwrap(),
                100,
                &key
            )
            .is_err()
        );
    }
}
