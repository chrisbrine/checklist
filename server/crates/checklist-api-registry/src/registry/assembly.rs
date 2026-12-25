use super::{Registry, Routers, Services, commands, host, mcp, objects, reads};
use axum::{Extension, Router, http::HeaderMap};
use checklist_api::activity::StreamAuthority;
use checklist_api::base::QueryReserve;
use checklist_store_core::AuthError;
use checklist_store_runtime::identity::{AgentAction, ReceiptAddress};
use std::sync::Arc;

impl Registry {
    pub(super) async fn mcp_response_authority(
        &self,
        access: &str,
        headers: &HeaderMap,
    ) -> Result<StreamAuthority, AuthError> {
        let observation = checklist_api::base::mcp::status_request(headers);
        let identity = self.0.config.identity.clone();
        let expected = Arc::new(identity.mcp_response_coverage(access, observation).await?);
        let access = Arc::<str>::from(access);
        Ok(StreamAuthority::new(move || {
            let (identity, expected, access) = (identity.clone(), expected.clone(), access.clone());
            async move {
                identity
                    .mcp_response_coverage(&access, observation)
                    .await
                    .is_ok_and(|current| current == *expected)
            }
        }))
    }

    pub(super) async fn receipt_response_authority(
        &self,
        access: &str,
        address: Arc<ReceiptAddress>,
        actions: Option<Arc<[AgentAction]>>,
    ) -> Result<StreamAuthority, AuthError> {
        let identity = self.0.config.identity.clone();
        let expected = Arc::new(
            identity
                .receipt_response_coverage(access, &address, actions.as_deref())
                .await?,
        );
        let access = Arc::<str>::from(access);
        let receipt = Arc::new((address, actions));
        Ok(StreamAuthority::new(move || {
            let (identity, expected, access, receipt) = (
                identity.clone(),
                expected.clone(),
                access.clone(),
                receipt.clone(),
            );
            async move {
                identity
                    .receipt_response_coverage(&access, &receipt.0, receipt.1.as_deref())
                    .await
                    .is_ok_and(|current| current == *expected)
            }
        }))
    }

    pub fn routers(&self) -> Routers {
        let Services {
            config,
            respond,
            intake,
            ..
        } = self.0.as_ref();
        let identity = config.identity.clone();
        let ordinary = self.ordinary_routes();
        let documents = checklist_api::media_authoring::document_router(identity, *respond).merge(
            checklist_api::media_intake::document_router(intake.clone(), *respond),
        );
        Routers {
            ordinary,
            documents,
            streams: reads::stream_router(self.clone())
                .merge(checklist_api::agents::router(
                    config.identity.clone(),
                    config.cursor_key,
                    *respond,
                    self.0.reserve,
                ))
                .merge(mcp::stream_router(self.clone())),
            mcp: mcp::router(self.clone()),
        }
    }

    fn owner_web_routes(&self) -> Router {
        checklist_api_identity::browser::owner_web_router(
            self.0.config.identity.clone(),
            self.0.cursor.clone(),
            self.0.respond,
            checklist_store_owner_service::owner_inbox::DRAFT_READINESS,
        )
    }

    fn ordinary_routes(&self) -> Router {
        let Services {
            config,
            respond,
            intake,
            decisions,
            ..
        } = self.0.as_ref();
        let identity = config.identity.clone();
        let known = mcp::known_agent_capability;
        let mut ordinary =
            checklist_api_identity::identity::router(identity.clone(), *respond, known)
            .merge(host::router(self.clone()))
            .merge(self.owner_web_routes())
            .merge(checklist_api::projects::application_router(
                identity.clone(),
                *respond,
            ))
            .merge(checklist_api::owner_settings_slice::application_router(
                identity.clone(),
                *respond,
            ))
            .merge(checklist_api_identity::owner_workspace::router(
                config.store.clone(),
                identity.clone(),
                checklist_store_owner_service::owner_inbox::WorkspaceCursorKey::new(
                    config.key_version as u32,
                    &config.cursor_key,
                ),
                *respond,
            ))
            .merge(checklist_api::media_authoring::router(
                identity.clone(),
                *respond,
            ))
            .merge(checklist_api::media_intake::router(
                intake.clone(),
                *respond,
            ))
            .merge(checklist_api::media_decisions::router(
                decisions.clone(),
                *respond,
            ))
            .merge(reads::router(self.clone()))
            .merge(commands::router(self.clone()))
            .merge(objects::router(self.clone()));
        if let Some(object) = &config.objects {
            ordinary = ordinary.merge(checklist_api_objects::object_routes::router(
                identity.clone(),
                config.pool.clone(),
                (object.objects.clone(), object.maintenance.clone()),
                *respond,
                &config.cursor_key,
                self.0.reserve,
            ));
        }
        ordinary.layer(Extension(QueryReserve(self.0.reserve)))
    }
}
