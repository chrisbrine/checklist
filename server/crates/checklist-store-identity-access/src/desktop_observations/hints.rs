use super::{AuthError, IdentityService};
use checklist_domain::communication::container_relay::Outcome;
use checklist_domain::identity::{Audience, MachineHost};
use checklist_store_core::{Error, Lane};
use checklist_store_identity::host_report::report_machine_host;
use checklist_store_native_service::desktop_observations::{
    HintFor, container_result, hint_page, hint_target, inactive_hint,
};
use serde_json::Value;
use uuid::Uuid;

pub use checklist_store_native_service::desktop_observations::{
    DeliveryHint, HintAuthority, HintPage,
};

#[derive(PartialEq, Eq)]
pub struct HintScope {
    issuer: String,
    generation: i64,
    epoch: i64,
    incarnation: Uuid,
}

impl HintScope {
    pub fn cursor_authority(&self) -> serde_json::Value {
        serde_json::json!([self.issuer, self.generation, self.epoch, self.incarnation])
    }
}

impl IdentityService {
    pub async fn delivery_hint_page(
        &self,
        bearer: &str,
        cursor: Option<(&HintScope, i64)>,
    ) -> Result<(HintScope, HintPage), AuthError> {
        self.hint_page_with_report(bearer, cursor, None).await
    }

    pub async fn open_delivery_hints(
        &self,
        bearer: &str,
        host: Option<&MachineHost>,
    ) -> Result<(HintScope, HintPage), AuthError> {
        self.hint_page_with_report(bearer, None, host).await
    }

    async fn hint_page_with_report(
        &self,
        bearer: &str,
        cursor: Option<(&HintScope, i64)>,
        host: Option<&MachineHost>,
    ) -> Result<(HintScope, HintPage), AuthError> {
        let lane = if host.is_some() {
            Lane::Write
        } else {
            Lane::Read
        };
        let (mut tx, installation) = self.primary.begin(lane).await?;
        let subject = self
            .check_access(
                &mut tx,
                bearer,
                Audience::Machine,
                installation.authority_epoch,
            )
            .await?;
        let scope = HintScope {
            issuer: subject.issuer_id().into(),
            generation: subject.generation(),
            epoch: subject.authority_epoch(),
            incarnation: self.primary.identity().incarnation,
        };
        if cursor.is_some_and(|(expected, _)| *expected != scope) {
            return Err(Error::Unauthorized.into());
        }
        let page = hint_page(
            &mut tx,
            (&scope.issuer, scope.generation),
            cursor.map(|(_, after)| after),
        )
        .await?;
        if let Some(host) = host {
            report_machine_host(&mut tx, &scope.issuer, scope.generation, host).await?;
        }
        tx.commit().await.map_err(Error::from)?;
        Ok((scope, page))
    }
}

impl IdentityService {
    pub async fn inactive_delivery_hint(
        &self,
        bearer: &str,
        session: Uuid,
        message: Uuid,
    ) -> Result<(), AuthError> {
        let (mut tx, subject) = self
            .authenticate_transaction(bearer, Audience::Machine)
            .await?;
        let target = hint_target(
            &mut tx,
            subject.issuer_id(),
            session,
            HintFor::Message(message),
        )
        .await?;
        tx.commit().await.map_err(Error::from)?;
        let (context, policy) = self.desktop_context(bearer, &target, true).await?;
        inactive_hint(context, &target, message, &policy).await
    }

    pub(super) async fn container_delivery_result(
        &self,
        bearer: &str,
        delivery: Uuid,
        (session, generation): (Uuid, i64),
        outcome: Outcome,
    ) -> Result<Value, AuthError> {
        if session.is_nil() || generation < 1 {
            return Err(Error::InvalidInput.into());
        }
        let (mut tx, subject) = self
            .authenticate_transaction(bearer, Audience::Machine)
            .await?;
        let target = hint_target(
            &mut tx,
            subject.issuer_id(),
            session,
            HintFor::Delivery(delivery),
        )
        .await?;
        if target.recipient_generation != generation {
            return Err(Error::Unauthorized.into());
        }
        tx.commit().await.map_err(Error::from)?;
        let (context, policy) = self.desktop_context(bearer, &target, true).await?;
        container_result(context, &target, delivery, outcome, &policy).await
    }
}

impl IdentityService {
    pub async fn check_delivery_hint_transport(
        &self,
        bearer: &str,
        expected: &HintScope,
        witnesses: &[HintAuthority],
    ) -> Result<(), AuthError> {
        let (mut tx, subject) = self
            .authenticate_transaction(bearer, Audience::Machine)
            .await?;
        if subject.issuer_id() != expected.issuer
            || subject.generation() != expected.generation
            || subject.authority_epoch() != expected.epoch
            || self.primary.identity().incarnation != expected.incarnation
        {
            return Err(Error::Unauthorized.into());
        }
        for proof in witnesses {
            proof
                .current(&mut tx)
                .await?
                .then_some(())
                .ok_or(Error::Unauthorized)?;
        }
        tx.commit().await.map_err(Error::from)?;
        Ok(())
    }
}
