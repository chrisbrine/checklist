//! Parallel command dispatch for communication, project, and workflow/review mutations.

mod communication;
mod external_items;
mod projects;
mod workflow;

use checklist_api_registry_core::{Input, RegistryCore};
use checklist_store_admission::Receipt;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::Mutation;
use futures_util::future::BoxFuture;

#[derive(Clone, Copy)]
pub(crate) struct Command<'a> {
    pub(crate) access: &'a str,
    pub(crate) method: &'a str,
    pub(crate) input: &'a Input,
    pub(crate) mutation: &'a Mutation<'a>,
}

impl<'a> Command<'a> {
    pub(crate) fn mutation(self) -> Mutation<'a> {
        let Mutation {
            command_id,
            admission,
            signature,
        } = *self.mutation;
        Mutation {
            command_id,
            admission,
            signature,
        }
    }
}

pub fn dispatch_work<'a>(
    core: &'a RegistryCore,
    access: &'a str,
    method: &'a str,
    input: &'a Input,
    mutation: Mutation<'a>,
) -> BoxFuture<'a, Result<Option<Receipt>, ReadError>> {
    Box::pin(async move {
        let command = Command {
            access,
            method,
            input,
            mutation: &mutation,
        };
        if let Some(receipt) = communication::dispatch(core, command).await? {
            return Ok(Some(receipt));
        }
        if let Some(receipt) = projects::dispatch(core, command).await? {
            return Ok(Some(receipt));
        }
        if let Some(receipt) = external_items::dispatch(core, command).await? {
            return Ok(Some(receipt));
        }
        workflow::dispatch(core, command).await
    })
}
