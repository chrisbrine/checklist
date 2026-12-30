use super::{Registry, Routers, host, objects};
use axum::{Extension, Router};
use checklist_api::base::QueryReserve;
use checklist_api_catalog::known_agent_capability;

impl Registry {
    pub fn routers(&self) -> Routers {
        let config = self.core.config();
        let respond = self.core.respond();
        let identity = config.identity.clone();
        let ordinary = self.ordinary_routes();
        let documents = checklist_api::media_authoring::document_router(identity, respond).merge(
            checklist_api::media_intake::document_router(self.core.intake().clone(), respond),
        );
        Routers {
            ordinary,
            documents,
            streams: checklist_api_reads::stream_router(self.core.clone())
                .merge(checklist_api::agents::router(
                    config.identity.clone(),
                    config.cursor_key,
                    respond,
                    self.core.reserve(),
                ))
                .merge(checklist_api_mcp::stream_router(self.mcp.clone())),
            mcp: checklist_api_mcp::router(self.mcp.clone()),
            webhooks: super::gitea_webhook::router(self.core.clone()),
        }
    }

    fn owner_web_routes(&self) -> Router {
        checklist_api_identity::browser::owner_web_router(
            self.core.config().identity.clone(),
            self.core.cursor().clone(),
            self.core.respond(),
            checklist_store_owner_service::owner_inbox::DRAFT_READINESS,
        )
    }

    fn media_routes(&self) -> Router {
        let respond = self.core.respond();
        let identity = self.core.config().identity.clone();
        checklist_api::media_authoring::router(identity, respond)
            .merge(checklist_api::media_intake::router(
                self.core.intake().clone(),
                respond,
            ))
            .merge(checklist_api::media_decisions::router(
                self.core.decisions().clone(),
                respond,
            ))
    }

    fn integrations_router(&self) -> Router {
        let config = self.core.config();
        let spawn_store = config.store.clone();
        checklist_api_integrations::registry::service_from_runtime(
            config.store.clone(),
            config.identity.clone(),
        )
        .with_respond(self.core.respond())
        .with_on_check_started(std::sync::Arc::new(move |run_id| {
            let reg = checklist_api_integrations::registry::shared_provider_registry();
            checklist_integration_runner::server_hook::spawn_check_run_for_store(
                spawn_store.primary(),
                spawn_store.integrations().clone(),
                reg,
                run_id,
            );
        }))
        .router()
    }

    fn ordinary_routes(&self) -> Router {
        let config = self.core.config();
        let respond = self.core.respond();
        let identity = config.identity.clone();
        let mut ordinary = checklist_api_identity::identity::router(
            identity.clone(),
            respond,
            known_agent_capability,
        )
        .merge(host::router(self.clone()))
        .merge(self.owner_web_routes())
        .merge(checklist_api::projects::application_router(
            identity.clone(),
            respond,
        ))
        .merge(checklist_api::owner_settings_slice::application_router(
            identity.clone(),
            respond,
        ))
        .merge(checklist_api_identity::owner_workspace::router(
            config.store.clone(),
            identity.clone(),
            checklist_store_owner_service::owner_inbox::WorkspaceCursorKey::new(
                config.key_version as u32,
                &config.cursor_key,
            ),
            respond,
        ))
        .merge(self.media_routes())
        .merge(self.integrations_router())
        .merge(checklist_api_reads::router(
            self.core.clone(),
            self.dispatch.clone(),
        ))
        .merge(checklist_api_reads::workflow_router(self.core.clone()))
        .merge(checklist_api_commands::router(
            self.core.clone(),
            self.dispatch.clone(),
        ))
        .merge(objects::router(self.clone()));
        if let Some(object) = &config.objects {
            ordinary = ordinary.merge(checklist_api_objects::object_routes::router(
                identity,
                config.pool.clone(),
                (object.objects.clone(), object.maintenance.clone()),
                respond,
                &config.cursor_key,
                self.core.reserve(),
            ));
        }
        ordinary.layer(Extension(QueryReserve(self.core.reserve())))
    }
}
