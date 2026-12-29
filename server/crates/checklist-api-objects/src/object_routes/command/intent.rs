use super::{
    super::{AttachmentCommandFailure, Failure, missing::Settlement},
    external_ref,
    staged::Add,
    wire,
};
use checklist_object_operations::{
    reads::Read, uploads::Reserve, versions::attachment_changes::Update,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

pub(in crate::object_routes) enum Action {
    Reserve(String),
    Commit(String, Uuid),
    Read,
    Release,
    Add,
    Update,
    SettleOriginal,
    SettleStorage,
}

#[derive(Clone)]
pub(super) enum Intent {
    Reserve(Reserve),
    Commit(Uuid, Uuid, &'static str),
    Lease(Read),
    Release(Release),
    Add(Uuid, Add),
    Update(Update),
    Settle(Settlement, bool),
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Release {
    pub(super) read_hold_id: String,
}

impl Intent {
    pub(super) fn method(&self) -> &'static str {
        match self {
            Self::Reserve(_) => "upload_reserve",
            Self::Commit(..) => "upload_commit",
            Self::Lease(_) => "attachment_read",
            Self::Release(_) => "attachment_read_release",
            Self::Add(..) => "attachment_add",
            Self::Update(_) => "attachment_update",
            Self::Settle(_, true) => "attachment_missing_settle",
            Self::Settle(_, false) => "storage_missing_settle",
        }
    }

    pub(super) fn capability(&self) -> &'static str {
        use checklist_object_operations::versions::Kind;
        match self {
            Self::Reserve(r) if r.kind == Kind::ProjectImport => "import_preview",
            Self::Reserve(r) if r.kind == Kind::ProjectIcon => "project_icon_import",
            Self::Reserve(_) => "attachment_add",
            Self::Commit(_, _, capability) => capability,
            _ => self.method(),
        }
    }

    pub(super) fn writes(&self) -> bool {
        !matches!(self, Self::Lease(_))
    }
}

/// A validated attachment intent with its original command digest input.
pub struct AttachmentCommand {
    pub(super) intent: Intent,
    pub(super) args: Value,
    pub(super) external_add: Option<(Uuid, external_ref::Add)>,
}

impl AttachmentCommand {
    fn new(intent: Intent, args: Value) -> Self {
        Self {
            intent,
            args,
            external_add: None,
        }
    }

    pub fn add(args: Value, command: Uuid) -> Result<Self, AttachmentCommandFailure> {
        if args["mode"] == "external_reference" {
            let ext = external_ref::Add::parse(args.clone())?;
            return Ok(Self {
                intent: Intent::Add(command, Add::placeholder(ext.task_id.clone())),
                args,
                external_add: Some((command, ext)),
            });
        }
        Ok(Self::new(
            Intent::Add(command, Add::parse(args.clone())?),
            args,
        ))
    }

    pub fn update(args: Value) -> Result<Self, AttachmentCommandFailure> {
        Ok(Self::new(
            Intent::Update(Update::parse(args.clone())?),
            args,
        ))
    }

    pub fn settle_original(args: Value) -> Result<Self, AttachmentCommandFailure> {
        Self::missing_settlement(args, true)
    }

    pub fn settle_storage(args: Value) -> Result<Self, AttachmentCommandFailure> {
        Self::missing_settlement(args, false)
    }

    fn missing_settlement(args: Value, original: bool) -> Result<Self, AttachmentCommandFailure> {
        Ok(Self::new(
            Intent::Settle(Settlement::parse(args.clone(), original)?, original),
            args,
        ))
    }

    pub fn read(args: Value) -> Result<Self, AttachmentCommandFailure> {
        let request: Read = serde_json::from_value(args.clone()).map_err(|_| Failure::invalid())?;
        if args.get("object_version").is_some() && request.object_version.is_none_or(|v| v <= 0) {
            return Err(Failure::invalid());
        }
        Ok(Self::new(Intent::Lease(request), args))
    }

    /// Apply broker read mode (whole-object streaming or bounded initial range) without changing the arguments digest.
    pub fn apply_read_mode(mut self, bounded: bool, stream_whole: bool) -> Self {
        if let Intent::Lease(read) = &mut self.intent
            && self.args.get("offset").is_none()
            && self.args.get("length").is_none()
        {
            wire::set_broker_read_mode(read, bounded, stream_whole);
        }
        self
    }

    pub fn release(args: Value) -> Result<Self, AttachmentCommandFailure> {
        let release: Release =
            serde_json::from_value(args.clone()).map_err(|_| Failure::invalid())?;
        Ok(Self::new(Intent::Release(release), args))
    }

    pub fn into_args(self) -> Value {
        self.args
    }
}

pub(super) fn parse_attachment(
    action: Action,
    command: Uuid,
    args: Value,
) -> Result<Intent, Failure> {
    let cmd = match action {
        Action::Read => AttachmentCommand::read(args),
        Action::Release => AttachmentCommand::release(args),
        Action::Add => AttachmentCommand::add(args, command),
        Action::Update => AttachmentCommand::update(args),
        Action::SettleOriginal => AttachmentCommand::settle_original(args),
        Action::SettleStorage => AttachmentCommand::settle_storage(args),
        Action::Reserve(_) | Action::Commit(_, _) => Err(Failure::invalid()),
    }?;
    Ok(cmd.intent)
}
