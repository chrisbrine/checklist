use super::{Fault, ReadState};
use checklist_domain::identity::{Digest, identifier_valid};
use checklist_store_core::Error;
use checklist_store_cursors::{open_page, seal_page};
use checklist_store_projects::{
    keys::{KeyKind, check_ident, resolve_id},
    workspace,
};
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
            || input.limit.is_some_and(|limit| !(1..=200).contains(&limit))
        {
            return Err(Error::InvalidInput.into());
        }
        check_ident("task_id", ticket)?;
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
    let resolved = resolve_id(db, project, KeyKind::Task, "task_id", ticket).await?;
    let ticket = resolved.as_str();
    let (manifest, total, now) = ticket_attachment_manifest(db, project, ticket).await?;
    let workspace = if state.owner {
        workspace::current(db, project, false).await?
    } else {
        None
    };
    let binding = binding(
        state,
        project,
        ticket,
        input.limit(),
        &manifest,
        workspace.as_ref(),
    )?;
    let offset = input
        .cursor
        .as_deref()
        .map(|token| open_page(token, &binding, now, state.key))
        .transpose()?
        .unwrap_or(0);
    let mut rows =
        attachment_rows(db, project, ticket, input.limit() + 1, offset, workspace).await?;
    let more = rows.len() > input.limit() as usize;
    rows.truncate(input.limit() as usize);
    let next = more
        .then(|| seal_page(offset + input.limit(), &binding, now, state.key))
        .transpose()?;
    Ok(json!({"attachments":rows,"total":total,"has_more":more,"next_cursor":next}))
}

async fn ticket_attachment_manifest(
    db: &mut PgConnection,
    project: &str,
    ticket: &str,
) -> Result<(String, i64, i64), Fault> {
    let visible: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.tickets
         WHERE project_id=$1 AND id=$2 AND NOT purged AND NOT trashed)",
    )
    .bind(project)
    .bind(ticket)
    .fetch_one(&mut *db)
    .await?;
    if !visible {
        return Err(Fault::Rule("NOT_FOUND", json!({"field": "task_id"})));
    }
    Ok(sqlx::query_as(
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
    .await?)
}

async fn attachment_rows(
    db: &mut PgConnection,
    project: &str,
    ticket: &str,
    limit: i64,
    offset: i64,
    workspace: Option<workspace::Workspace>,
) -> Result<Vec<Value>, Fault> {
    let revision = workspace.as_ref().map(|workspace| workspace.revision);
    let local = workspace.map(|workspace| {
        json!({"workspace_revision":workspace.revision,"machine_id":workspace.machine_id,
            "root_ref":workspace.root_ref})
    });
    Ok(sqlx::query_scalar(include_str!("attachment_rows.sql"))
        .bind(project)
        .bind(ticket)
        .bind(limit)
        .bind(offset)
        .bind(revision)
        .bind(local)
        .fetch_all(db)
        .await?)
}

fn binding(
    state: &ReadState<'_>,
    project: &str,
    ticket: &str,
    limit: i64,
    manifest: &str,
    workspace: Option<&workspace::Workspace>,
) -> Result<String, Error> {
    let basis = (
        "attachment-list-v1",
        &state.binding,
        project,
        ticket,
        limit,
        manifest,
    );
    let digest = match workspace {
        Some(workspace) => Digest::canonical(&(basis, workspace.revision))?,
        None => Digest::canonical(&basis)?,
    };
    Ok(digest.to_string())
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
        for bad in ["", "bad\nkey", &"x".repeat(513)] {
            match Input::parse("project", bad, &json!({})).err() {
                Some(Fault::Rule("INVALID_INPUT", details)) => {
                    assert_eq!(details, json!({"field": "task_id"}));
                }
                other => panic!("expected field-tagged INVALID_INPUT for {bad:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn attachment_cursors_bind_reader_grants_store_ticket_limit_and_metadata() {
        let key = [7; 32];
        let mut state = ReadState {
            owner: false,
            grants: &[],
            workspace_project: None,
            binding: json!(["store", "reader", 1]),
            key: &key,
        };
        let first = binding(&state, "project", "ticket", 1, "rows", None).unwrap();
        let token = seal_page(1, &first, 100, &key).unwrap();
        assert_eq!(open_page(&token, &first, 100, &key).unwrap(), 1);
        for changed in [
            binding(&state, "other", "ticket", 1, "rows", None).unwrap(),
            binding(&state, "project", "other", 1, "rows", None).unwrap(),
            binding(&state, "project", "ticket", 2, "rows", None).unwrap(),
            binding(&state, "project", "ticket", 1, "changed", None).unwrap(),
        ] {
            assert!(open_page(&token, &changed, 100, &key).is_err());
        }
        state.binding = json!(["store", "reader", 2]);
        assert!(
            open_page(
                &token,
                &binding(&state, "project", "ticket", 1, "rows", None).unwrap(),
                100,
                &key
            )
            .is_err()
        );
        state.binding = json!(["other-store", "reader", 1]);
        assert!(
            open_page(
                &token,
                &binding(&state, "project", "ticket", 1, "rows", None).unwrap(),
                100,
                &key
            )
            .is_err()
        );
    }
}
