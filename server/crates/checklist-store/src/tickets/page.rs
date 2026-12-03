use super::{projection, raw};
use crate::{
    Error,
    projects::{Fault, ReadState, project_list, taxonomy},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_domain::identity::{Digest, identifier_valid};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashSet};

type Unit = (String, Option<String>, Option<String>, i64);

#[derive(sqlx::FromRow)]
struct Window {
    scoped: i64,
    matched: i64,
    window: Value,
    search_fits: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct View {
    surface: String,
    status_filter: String,
    tag_filter: String,
    group_by: String,
    order_by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    planned_assignee: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actual_assignee: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    epic_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    triage_id: Option<String>,
}

impl View {
    fn validate(&self) -> Result<(), Error> {
        if !matches!(
            self.surface.as_str(),
            "tickets" | "overview" | "archived" | "trash"
        ) || !matches!(self.group_by.as_str(), "status" | "epic" | "none")
            || !matches!(
                self.order_by.as_str(),
                "manual" | "priority" | "updated_desc"
            )
            || self.status_filter.len() > 4000
            || self.tag_filter.len() > 4000
            || self
                .tag_mode
                .as_deref()
                .is_some_and(|m| !matches!(m, "any" | "all" | "none"))
            || [
                &self.planned_assignee,
                &self.actual_assignee,
                &self.epic_id,
                &self.triage_id,
            ]
            .into_iter()
            .flatten()
            .any(|value| value.is_empty() || value.len() > 4000 || value.contains('\0'))
            || self.tag_ids.as_ref().is_some_and(|ids| {
                ids.len() > 100
                    || ids.iter().collect::<HashSet<_>>().len() != ids.len()
                    || ids
                        .iter()
                        .any(|id| id.is_empty() || id.len() > 4000 || id.contains('\0'))
            })
        {
            return Err(Error::InvalidInput);
        }
        Ok(())
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Input {
    view: Option<View>,
    text: String,
    limit: Option<i64>,
    locale: Option<String>,
    archived: bool,
    cursor: Option<String>,
    status_ids: Vec<String>,
    keys: Option<Vec<String>>,
    fields: Vec<String>,
    epic_id: Option<String>,
    triage_id: Option<String>,
}

pub(crate) async fn page(
    db: &mut PgConnection,
    p: Option<&str>,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<(Value, String), Fault> {
    let input: Input = serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)?;
    let view = input.view.as_ref();
    let owner_view = view.is_some();
    if owner_view && !state.owner {
        return Err(Error::Unauthorized.into());
    }
    if let Some(view) = view {
        view.validate()?;
    }
    let locale = input.locale.as_deref().unwrap_or("en-US");
    if locale.len() > 64
        || locale.is_empty()
        || !locale
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(Error::InvalidInput.into());
    }
    let query = if owner_view {
        input.text.trim()
    } else {
        &input.text
    };
    if query.len() > 4000
        || query.contains('\0')
        || input.status_ids.len() > 200
        || input.keys.as_ref().is_some_and(|keys| {
            keys.len() > 200
                || keys
                    .iter()
                    .any(|key| key.is_empty() || key.len() > 4000 || key.contains('\0'))
        })
    {
        return Err(Error::InvalidInput.into());
    }
    let projects = if owner_view {
        project_list(db, state).await?
    } else {
        Vec::new()
    };
    let ids = if let Some(p) = p {
        vec![p]
    } else if !owner_view {
        let [(bound, _)] = state.grants else {
            return Err(Error::Unauthorized.into());
        };
        vec![bound.as_str()]
    } else {
        projects
            .iter()
            .filter(|row| row["archived"] != true)
            .filter_map(|row| row["id"].as_str())
            .collect()
    };
    for (group, sql) in [
        (
            &input.epic_id,
            "SELECT EXISTS(SELECT 1 FROM checklist.epics WHERE id=$1 AND project_id=ANY($2::text[]))",
        ),
        (
            &input.triage_id,
            "SELECT EXISTS(SELECT 1 FROM checklist.triages WHERE id=$1 AND project_id=ANY($2::text[]))",
        ),
    ] {
        if let Some(id) = group {
            if !identifier_valid(id) {
                return Err(Error::InvalidInput.into());
            }
            if !sqlx::query_scalar::<_, bool>(sql)
                .bind(id)
                .bind(&ids)
                .fetch_one(&mut *db)
                .await?
            {
                return Err(Error::NotFound.into());
            }
        }
    }
    let fields = selected_fields(db, &ids, &input.fields).await?;
    let keys: Option<Vec<String>> = match input.keys {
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
    let limit = input.limit.unwrap_or(200).clamp(1, 200);
    let surface = view.map_or("tickets", |v| v.surface.as_str());
    let include_triages = owner_view && matches!(surface, "tickets" | "archived");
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
    let (fence, retention_epoch, now, matcher):(i64,i64,i64,String)=sqlx::query_as("SELECT GREATEST(
        COALESCE((SELECT max(seq) FROM unnest($1::text[]) AS coverage(id)
            CROSS JOIN LATERAL (SELECT seq FROM checklist.events WHERE project_id=coverage.id ORDER BY seq DESC LIMIT 1) e),0),
        COALESCE((SELECT seq FROM checklist.events WHERE project_id IS NULL ORDER BY seq DESC LIMIT 1),0)),
        event_window_epoch,extract(epoch from statement_timestamp())::bigint,
        COALESCE(pg_collation_actual_version('checklist.ticket_search_default'::regcollation),'unknown')
        FROM checklist.installation WHERE singleton")
        .bind(&ids).fetch_one(&mut *db).await?;
    let query_key = Digest::canonical(&(
        &state.binding,
        &ids,
        &query_input,
        &fields,
        limit,
        locale,
        &matcher,
        view,
        "ticket-page-v1",
    ))?
    .to_string();
    let binding = Digest::canonical(&(&query_key, fence, retention_epoch))?.to_string();
    let offset = input
        .cursor
        .as_deref()
        .map(|token| open_page(token, &binding, now, state.key))
        .transpose()?
        .unwrap_or(0);
    let pattern = pattern(query);
    let Window {
        scoped,
        matched,
        window,
        search_fits,
    } = sqlx::query_as(include_str!("window.sql"))
    .bind(&ids)
    .bind(query_input)
    .bind(&pattern)
    .bind(locale)
    .bind(owner_view)
    .bind(include_triages)
    .bind(offset)
    .bind(limit + 1)
    .fetch_one(&mut *db)
    .await?;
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
    let mut tasks = Vec::new();
    let mut ordinary = Vec::new();
    let mut groups = Vec::new();
    let mut seen = HashSet::new();
    for (pid, task, group, count) in &units {
        if let Some(group) = group {
            if seen.insert((pid, group)) {
                groups.push(triage_summary(db, pid, group, &units, *count).await?);
            }
        } else if let Some(task) = task {
            ordinary.push(task);
        }
        if let Some(task) = task {
            let value = raw(db, pid, task).await?;
            let mut value = projection(db, pid, value).await?;
            if !fields.is_empty() {
                value
                    .as_object_mut()
                    .ok_or(Error::Conflict)?
                    .retain(|key, _| fields.contains(key));
            }
            tasks.push(value);
        }
    }
    if !owner_view {
        return Ok((
            json!({"tasks":tasks,"total":matched,"has_more":more,"next_cursor":next,"previous_cursor":previous}),
            binding,
        ));
    }
    let statuses = taxonomy::rows(db, &ids, "status").await?;
    let tags = taxonomy::rows(db, &ids, "tag").await?;
    let epics = facet_groups(db, &ids, "epics").await?;
    let triages = facet_groups(db, &ids, "triages").await?;
    let (outstanding,human):(i64,i64)=sqlx::query_as("SELECT
        (SELECT count(*) FROM checklist.human_requests
          WHERE project_id=ANY($1::text[]) AND state NOT IN ('answered','canceled','cancelled','superseded','resolved')),
        (SELECT count(*) FROM checklist.tickets t LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
          WHERE t.project_id=ANY($1::text[]) AND NOT t.archived AND NOT t.trashed AND NOT t.purged
            AND COALESCE(s.category,'') NOT IN ('done','completed','canceled','cancelled')
            AND (t.assigned_owner OR t.details->>'planned_assignee'='human' OR t.details->'planned_assignee'->>'kind'='human' OR t.details->>'assignee'='human'))")
        .bind(&ids)
        .fetch_one(&mut *db).await?;
    let (request_count, requests) = if surface == "overview" {
        overview(db, &ids, query, &pattern, locale).await?
    } else {
        (0, json!([]))
    };
    Ok((
        json!({"schema_version":1,"tickets_page":{
            "query_key":query_key,"content_cursor":seal_page(0,&format!("content:{binding}"),now,state.key)?,
            "tasks":tasks,"scoped_count":scoped,"matched_count":matched,"has_more":more,"next_cursor":next,"previous_cursor":previous,
            "triages":groups,"ordinary_ids":ordinary,"projects":projects,"statuses":statuses,"tags":tags,"epics":epics,"filter_triages":triages,
            "outstanding_request_count":outstanding,"human_task_count":human,"overview_requests":requests,"overview_request_count":request_count,
            "service":{},
        }}),
        binding,
    ))
}

fn pattern(text: &str) -> String {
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

async fn selected_fields(
    db: &mut PgConnection,
    ids: &[&str],
    fields: &[String],
) -> Result<BTreeSet<String>, Fault> {
    if fields.is_empty() {
        return Ok(BTreeSet::new());
    }
    if fields.len() > 200 {
        return Err(Error::InvalidInput.into());
    }
    let known = "id key revision project_id title brief body acceptance acceptance_revision kind readiness effective_readiness status_id status_name status_category status status_reason priority order tag_ids tags planned_assignee assignee assignment_reason epic_id needs_epic starter_fields archived trashed created_at updated_at created_by origin active_attention work_health active_attempt_id active_verification_request_id current_manifest_id completed_at disposition duplicate_of_task_id prerequisites prerequisite_ids required_prerequisite_ids prerequisite_blockers prerequisites_satisfied queue_eligible pickup_eligible canonical_task_id blocked_reason";
    let mut selected = BTreeSet::from(["id".to_owned(), "key".to_owned(), "revision".to_owned()]);
    let mut valid: BTreeSet<_> = known.split(' ').map(str::to_owned).collect();
    if fields.iter().any(|field| !valid.contains(field)) {
        let stored: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT keys.key FROM checklist.tickets
             CROSS JOIN LATERAL jsonb_object_keys(details) AS keys(key)
             WHERE project_id=ANY($1::text[])",
        )
        .bind(ids)
        .fetch_all(db)
        .await?;
        valid.extend(stored);
        if fields.iter().any(|field| !valid.contains(field)) {
            return Err(Fault::Rule("INVALID_INPUT", json!({"valid_fields":valid})));
        }
    }
    selected.extend(fields.iter().cloned());
    Ok(selected)
}

async fn facet_groups(
    db: &mut PgConnection,
    ids: &[&str],
    table: &str,
) -> Result<Vec<Value>, Error> {
    let sql = match table {
        "epics" => {
            "SELECT jsonb_build_object('id',id,'project_id',project_id,'key',key,'name',name) FROM checklist.epics WHERE project_id=ANY($1::text[]) ORDER BY storage_order LIMIT 10001"
        }
        "triages" => {
            "SELECT jsonb_build_object('id',id,'project_id',project_id,'key',key,'name',name) FROM checklist.triages WHERE project_id=ANY($1::text[]) ORDER BY storage_order LIMIT 10001"
        }
        _ => return Err(Error::InvalidInput),
    };
    let data: Vec<Value> = sqlx::query_scalar(sql).bind(ids).fetch_all(db).await?;
    if data.len() > 10000 {
        return Err(Error::Conflict);
    }
    Ok(data)
}

async fn overview(
    db: &mut PgConnection,
    ids: &[&str],
    query: &str,
    pattern: &str,
    locale: &str,
) -> Result<(i64, Value), Error> {
    Ok(sqlx::query_as("WITH matching AS MATERIALIZED (
        SELECT r.storage_order,r.details || r.form || jsonb_strip_nulls(jsonb_build_object(
            'id',r.id,'project_id',r.project_id,'task_id',r.task_id,'revision',r.revision,
            'state',r.state,'blocking',r.blocking,'created_at',r.created_at,'form_revision',r.form_revision,
            'task_key',COALESCE(t.key,''),'project_name',p.name)) AS request
        FROM checklist.human_requests r JOIN checklist.projects p ON p.id=r.project_id
        LEFT JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.task_id
        WHERE r.project_id=ANY($1::text[]) AND r.state NOT IN ('answered','canceled','cancelled','superseded','resolved')
          AND ($2='' OR checklist.ticket_contains(COALESCE(r.form->>'title',r.details->>'title','') || ' ' ||
            COALESCE(t.key,'') || ' ' || p.name,$3,$4)))
        SELECT (SELECT count(*) FROM matching),COALESCE((SELECT jsonb_agg(request ORDER BY storage_order)
            FROM (SELECT * FROM matching ORDER BY storage_order LIMIT 3) preview),'[]')").bind(ids).bind(query)
        .bind(pattern).bind(locale).fetch_one(db).await?)
}

async fn triage_summary(
    db: &mut PgConnection,
    pid: &str,
    gid: &str,
    units: &[Unit],
    matching: i64,
) -> Result<Value, Error> {
    let page_members: Vec<_> = units
        .iter()
        .filter(|(p, _, g, _)| p == pid && g.as_deref() == Some(gid))
        .filter_map(|(_, t, _, _)| t.as_deref())
        .collect();
    let mut row:Value=sqlx::query_scalar("WITH members AS (
        SELECT s.id,s.name,s.category,t.active_attempt_id FROM checklist.triage_memberships m
        JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id LEFT JOIN checklist.statuses s
        ON s.project_id=t.project_id AND s.id=t.status_id
        WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL
      ), counts AS (
        SELECT COALESCE(name,'') name,COALESCE(category,'unknown') category,count(*) count
          FROM members GROUP BY name,category
      ), holder AS (
        SELECT o.session_id,o.state,s.provider,o.details->>'actor_display' AS actor_display,
            s.authorization_generation=o.authorization_generation AND s.ended_at IS NULL AS current
        FROM checklist.triage_orchestrations o LEFT JOIN checklist.sessions s ON s.id=o.session_id
        WHERE o.project_id=$1 AND o.triage_id=$2 ORDER BY o.ended_at DESC NULLS FIRST,o.revision DESC LIMIT 1
      ), summary AS (
        SELECT count(*) total,count(DISTINCT id)=1 AS uniform,min(id) item,min(name) label,min(category) category,
            count(*) FILTER(WHERE active_attempt_id IS NOT NULL OR category='active') working FROM members
      )
      SELECT jsonb_build_object('id',g.id,'project_id',g.project_id,'revision',g.revision,'kind','triage',
        'key',g.key,'name',g.name,'purpose',COALESCE(g.details->>'purpose',''),'phase',COALESCE(g.details->>'phase',''),
        'archived',g.archived,'member_count',s.total,'status_state',CASE WHEN s.uniform THEN 'uniform' ELSE 'mixed' END,
        'status_id',CASE WHEN s.uniform THEN s.item END,'status_name',CASE WHEN s.uniform THEN s.label ELSE 'Mixed' END,
        'status_category',CASE WHEN s.uniform THEN s.category ELSE 'mixed' END,
        'member_status_counts',COALESCE((SELECT jsonb_agg(to_jsonb(c) ORDER BY name) FROM counts c),'[]'),
        'member_working_count',s.working,'active_attention',COALESCE(h.state='active',false) OR s.working>0)
        || CASE WHEN h.state IS NOT NULL THEN jsonb_build_object('orchestration',jsonb_build_object(
             'session_id',h.session_id,'state',h.state,'provider',COALESCE(h.provider,''),'actor_display',COALESCE(h.actor_display,'')))
             ELSE '{}'::jsonb END
        || CASE WHEN h.state='active' THEN jsonb_build_object('orchestration_connection',
             CASE WHEN h.current THEN 'current' ELSE 'recovery_required' END) ELSE '{}'::jsonb END
      FROM checklist.triages g CROSS JOIN summary s LEFT JOIN holder h ON true WHERE g.project_id=$1 AND g.id=$2")
      .bind(pid).bind(gid).fetch_optional(db).await?.ok_or(Error::NotFound)?;
    row["matching_count"] = json!(matching);
    row["page_member_ids"] = json!(page_members);
    row["members_complete"] = json!(false);
    Ok(row)
}

pub(crate) fn seal_page(offset: i64, binding: &str, now: i64, key: &[u8]) -> Result<String, Error> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| Error::Conflict)?;
    let cipher = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| Error::Conflict)?,
    );
    let mut data = [offset.to_be_bytes(), now.to_be_bytes()].concat();
    cipher
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(binding),
            &mut data,
        )
        .map_err(|_| Error::Conflict)?;
    Ok(URL_SAFE_NO_PAD.encode([nonce.as_slice(), &data].concat()))
}

pub(crate) fn open_page(token: &str, binding: &str, now: i64, key: &[u8]) -> Result<i64, Error> {
    if token.len() != 59 {
        return Err(Error::CursorReset);
    }
    let mut wire = URL_SAFE_NO_PAD
        .decode(token)
        .map_err(|_| Error::CursorReset)?;
    let (nonce, data) = wire.split_at_mut(12);
    let cipher = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| Error::CursorReset)?,
    );
    let clear = cipher
        .open_in_place(
            aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| Error::CursorReset)?,
            aead::Aad::from(binding),
            data,
        )
        .map_err(|_| Error::CursorReset)?;
    let (offset, at) = clear.split_at(8);
    let offset = i64::from_be_bytes(offset.try_into().map_err(|_| Error::CursorReset)?);
    let at = i64::from_be_bytes(at.try_into().map_err(|_| Error::CursorReset)?);
    if offset < 0 || !(0..=86400).contains(&now.saturating_sub(at)) {
        return Err(Error::CursorReset);
    }
    Ok(offset)
}
