use super::*;

impl Identity {
    pub(crate) fn fixture(
        config: &Config,
        api: &Upstream,
        server: Uuid,
        incarnation: Uuid,
    ) -> (Self, String) {
        let key = SigningKey::fixture();
        let public = key.public_key();
        let pairing = Pairing {
            issuer_id: config.issuer_id.clone(),
            issuer_generation: "1".into(),
            server_id: server,
            incarnation,
            approval_id: Uuid::new_v4(),
            fingerprint: key.fingerprint(),
            login: config.expected_login.clone(),
            browser_origin: config.expected_browser_origin.clone(),
            api_origin: api.origin_text.clone(),
            refresh_token: None,
        };
        let access = Access {
            token: "fixture-browser-token".into(),
            expires: Instant::now() + Duration::from_secs(600),
        };
        (
            Self {
                volume: Volume::fixture(),
                key,
                state: Arc::new(RwLock::new((pairing, Some(access)))),
            },
            public,
        )
    }
}
