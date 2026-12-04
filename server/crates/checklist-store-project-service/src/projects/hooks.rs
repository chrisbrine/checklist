use super::*;
use std::{future::Future, pin::Pin};
pub type HookFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
#[derive(Clone, Copy)]
pub struct Projection<'a> {
    pub owner: bool,
    pub origin: Option<&'a Origin>,
}
pub struct PolicyChange<'a> {
    pub project: &'a str,
    pub current: &'a Value,
    pub args: &'a Value,
    pub actor: &'a Actor,
}
pub trait ProjectHooks: Send + Sync {
    fn settings_changed(&self, args: &Value) -> Result<bool, Error>;
    fn apply_settings<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project: &'a str,
        args: &'a Value,
    ) -> HookFuture<'a, Result<(), Error>>;
    fn apply_policy<'a>(
        &'a self,
        db: &'a mut PgConnection,
        change: PolicyChange<'a>,
        events: &'a mut Vec<EventDraft>,
    ) -> HookFuture<'a, Result<(), Fault>>;
    fn context_notices<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project: &'a str,
        actor: &'a Actor,
        tickets: &'a [String],
        events: &'a mut Vec<EventDraft>,
    ) -> HookFuture<'a, Result<(), Fault>>;
    fn project_ticket<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project: &'a str,
        ticket: &'a mut Value,
        projection: Projection<'a>,
    ) -> HookFuture<'a, Result<(), Fault>>;
}
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub actor: &'a Actor,
    pub origin: Option<&'a Origin>,
    pub hooks: &'a dyn ProjectHooks,
}
pub struct Effects<'a> {
    pub actor: &'a Actor,
    pub events: &'a mut Vec<EventDraft>,
    pub origin: Option<&'a Origin>,
    pub hooks: &'a dyn ProjectHooks,
}
