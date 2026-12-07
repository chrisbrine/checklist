//! Authenticated owner settings command assembly.
use crate::{
    admission::{Receipt, RemovalScope},
    identity::{AuthError, IdentityService, Mutation, OwnerCommand},
};
use checklist_domain::owner_settings_slice::{Policy, SAVE};
use checklist_store_communication_service::communication::{Author, apply};
use checklist_store_owner_service::owner_settings_slice as service;
pub(crate) use service::apply_settings_patch;
pub(super) use service::view;
pub use service::{SettingsPatch, View};
pub async fn read(
    identity: &IdentityService,
    access: &str,
    project: &str,
) -> Result<View, AuthError> {
    identity.read_project_settings(access, project).await
}
pub struct Save<'a> {
    pub project: &'a str,
    pub mutation: Mutation<'a>,
    pub expected_revision: i64,
    /// The normalized scope-bound validator signed as the logical `if_match` argument.
    pub if_match: Option<&'a str>,
    pub policy: Option<Policy>,
    pub reason: Option<&'a str>,
    pub explicit_mode: bool,
}

pub async fn save_with_settings(
    identity: &IdentityService,
    access: &str,
    save: Save<'_>,
    patch: SettingsPatch,
) -> Result<Receipt, AuthError> {
    let service::Prepared { args, change } = service::prepare(
        service::SettingsInput {
            project: save.project,
            device: save
                .mutation
                .signature
                .map(|headers| headers.device_id.as_str()),
            expected_revision: save.expected_revision,
            if_match: save.if_match,
            policy: save.policy,
            reason: save.reason,
            explicit_mode: save.explicit_mode,
        },
        patch,
    )?;
    let command = OwnerCommand {
        method: SAVE,
        project: Some(save.project),
        command_id: save.mutation.command_id,
        admission: save.mutation.admission,
        signature: save.mutation.signature,
        args: &args,
        legacy_digest: None,
        removal_scope: RemovalScope::Project,
        removes_content: false,
    };
    identity
        .submit_owner_with_work_fence(access, command, true, move |db, owner| {
            Box::pin(service::apply(
                db,
                change.clone(),
                owner,
                |db, project, args, owner| {
                    Box::pin(apply(
                        db,
                        "message_send",
                        project,
                        args,
                        Author::Owner(owner),
                    ))
                },
            ))
        })
        .await
}
