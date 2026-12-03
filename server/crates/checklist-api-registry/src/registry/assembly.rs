use super::{Registry, Routers, Services, commands, host, mcp, objects, reads};
use axum::Router;

impl Registry {
    pub fn routers(&self) -> Routers {
        let Services {
            config,
            respond,
            intake,
            ..
        } = self.0.as_ref();
        let identity = config.identity.clone();
        let ordinary = self.ordinary_routes();
        let documents =
            checklist_api_http::media_authoring::document_router(identity, *respond).merge(
                checklist_api_http::media_intake::document_router(intake.clone(), *respond),
            );
        Routers {
            ordinary,
            documents,
            streams: reads::stream_router(self.clone())
                .merge(checklist_api_http::agents::router(
                    config.identity.clone(),
                    config.cursor_key,
                    *respond,
                    self.0.reserve,
                ))
                .merge(mcp::stream_router(self.clone())),
            mcp: mcp::router(self.clone()),
        }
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
        let mut ordinary = checklist_api_http::identity::router(identity.clone(), *respond)
            .merge(host::router(self.clone()))
            .merge(checklist_api_http::projects::application_router(
                identity.clone(),
                *respond,
            ))
            .merge(
                checklist_api_http::owner_settings_slice::application_router(
                    identity.clone(),
                    *respond,
                ),
            )
            .merge(checklist_api_http::owner_inbox::router(
                config.store.clone(),
                identity.clone(),
                checklist_store::owner_inbox::WorkspaceCursorKey::new(
                    config.key_version as u32,
                    &config.cursor_key,
                ),
                *respond,
            ))
            .merge(checklist_api_http::media_authoring::router(
                identity.clone(),
                *respond,
            ))
            .merge(checklist_api_http::media_intake::router(
                intake.clone(),
                *respond,
            ))
            .merge(checklist_api_http::media_decisions::router(
                decisions.clone(),
                *respond,
            ))
            .merge(reads::router(self.clone()))
            .merge(commands::router(self.clone()))
            .merge(objects::router(self.clone()));
        if let Some(object) = &config.objects {
            ordinary = ordinary.merge(checklist_api_http::object_routes::router(
                identity.clone(),
                config.pool.clone(),
                object.objects.clone(),
                *respond,
            ));
        }
        ordinary
    }
}
