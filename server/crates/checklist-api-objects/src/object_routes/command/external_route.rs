use super::{
    Action, Admitted, AttachmentCommand, Caller, Failure, Intent, ObjectCommands,
    enrich_intent_failure, external_ref,
};
use checklist_domain::identity::Permission;
use checklist_store_core::postgres::Pool;
use checklist_store_runtime::identity::{IdentityService, Mutation};
use serde_json::Value;
use uuid::Uuid;

pub(super) enum RouteResult<'a> {
    Admitted(Box<Admitted<'a>>),
    Direct(Value),
}

fn copy_mutation<'a>(m: &Mutation<'a>) -> Mutation<'a> {
    Mutation { command_id: m.command_id, admission: m.admission, signature: m.signature }
}

async fn try_unmanaged_update(
    ctx: (&IdentityService, &Pool, &Caller<'_>),
    project: &str, args: &Value, mutation: &Mutation<'_>,
) -> Result<Option<Value>, Failure> {
    let action = args["action"].as_str().unwrap_or("");
    let Some(id) = args["attachment_id"].as_str() else { return Ok(None); };
    if !matches!(action, "keep_original" | "release_own_hold") { return Ok(None); }
    if !external_ref::authorized_external(ctx, project, ("attachment_update", Permission::Write, id)).await? {
        return Ok(None);
    }
    external_ref::execute(ctx.0, ctx.2, project, external_ref::Target::UnmanagedUpdate, args, copy_mutation(mutation))
        .await.map(Some)
}

pub(super) async fn try_mcp(
    commands: &ObjectCommands, caller: &Caller<'_>, project: &str,
    command: &AttachmentCommand, mutation: &Mutation<'_>,
) -> Result<Option<Value>, Failure> {
    let ctx = (commands.identity.as_ref(), &commands.pool, caller);
    if let Some((cmd, ext)) = &command.external_add {
        let target = external_ref::Target::Add(*cmd, Box::new(ext.clone()));
        return external_ref::execute(&commands.identity, caller, project, target, &command.args, copy_mutation(mutation)).await.map(Some);
    }
    if let Intent::Lease(read) = &command.intent
        && external_ref::authorized_external(ctx, project, ("attachment_read", Permission::Read, &read.attachment_id)).await?
    {
        let target = external_ref::Target::Read(read.clone());
        return external_ref::execute(&commands.identity, caller, project, target, &command.args, copy_mutation(mutation)).await.map(Some);
    }
    if matches!(command.intent, Intent::Update(_)) {
        return try_unmanaged_update(ctx, project, &command.args, mutation).await;
    }
    Ok(None)
}

pub(super) async fn try_http(
    (identity, pool, caller): (&IdentityService, Option<&Pool>, &Caller<'_>),
    action: &Action, (project, command, args): (&str, Uuid, &Value), mutation: &Mutation<'_>,
) -> Result<Option<Value>, Failure> {
    let Some(pool) = pool else { return Ok(None); };
    let ctx = (identity, pool, caller);
    match action {
        Action::Add if args["mode"] == "external_reference" => {
            let target = external_ref::Target::Add(command, Box::new(external_ref::Add::parse(args.clone())?));
            external_ref::execute(identity, caller, project, target, args, copy_mutation(mutation)).await.map(Some)
        }
        Action::Read => try_http_read(ctx, (project, args), mutation).await,
        Action::Update => try_unmanaged_update(ctx, project, args, mutation).await,
        _ => Ok(None),
    }
}

async fn try_http_read(
    ctx: (&IdentityService, &Pool, &Caller<'_>),
    (project, args): (&str, &Value), mutation: &Mutation<'_>,
) -> Result<Option<Value>, Failure> {
    let cmd = AttachmentCommand::read(args.clone())?;
    let Intent::Lease(ref read) = cmd.intent else { return Ok(None); };
    let is_ext = external_ref::authorized_external(ctx, project, ("attachment_read", Permission::Read, &read.attachment_id))
        .await.map_err(|f| enrich_intent_failure(f, project, &cmd.intent))?;
    if !is_ext { return Ok(None); }
    let target = external_ref::Target::Read(read.clone());
    external_ref::execute(ctx.0, ctx.2, project, target, args, copy_mutation(mutation))
        .await.map(Some).map_err(|f| enrich_intent_failure(f, project, &cmd.intent))
}
