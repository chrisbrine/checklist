use crate::{AwaitedReceipt, Input, ReceiptWaitDeadline};
use futures_util::future::BoxFuture;
use std::time::Duration;

/// Dynamic boundary allowing `checklist-api-mcp` to invoke command, receipt, and named-read
/// handlers without depending on `checklist-api-commands` or `checklist-api-reads`.
pub trait RegistryDispatch: Send + Sync {
    fn dispatch_command<'a>(
        &'a self,
        access: &'a str,
        method: &'a str,
        input: &'a Input,
        mutation: checklist_store_runtime::identity::Mutation<'a>,
    ) -> BoxFuture<
        'a,
        Result<checklist_store_admission::Receipt, checklist_store_projects::ReadError>,
    >;

    fn message_wire<'a>(
        &'a self,
        access: &'a str,
        project: Option<&'a str>,
        receipt: &'a checklist_store_admission::Receipt,
    ) -> BoxFuture<'a, Result<Option<String>, checklist_store_core::AuthError>>;

    fn await_addressed<'a>(
        &'a self,
        access: &'a str,
        locator: checklist_store_runtime::identity::ReceiptLocator,
        project: Option<&'a str>,
        wait: Option<Duration>,
        transport: Option<&'a ReceiptWaitDeadline>,
    ) -> BoxFuture<'a, AwaitedReceipt>;

    fn read_named<'a>(
        &'a self,
        access: &'a str,
        method: &'a str,
        args: &'a serde_json::Value,
    ) -> BoxFuture<'a, Result<serde_json::Value, checklist_store_projects::ReadError>>;
}
