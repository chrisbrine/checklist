use super::{IpAddr, Profile, Settings};

impl Settings {
    pub(super) fn validate_browser(&self) -> Result<(), &'static str> {
        match (self.web_server_addr, self.web_gateway_peer) {
            (None, None) => {}
            (Some(IpAddr::V4(server)), Some(IpAddr::V4(peer)))
                if server != peer
                    && server.is_private()
                    && peer.is_private()
                    && self.profile == Profile::Tls
                    && self.listen_addr == ([0, 0, 0, 0], 8443).into()
                    && self.identity_key_file.is_some() => {}
            _ => return Err("invalid private browser ingress settings"),
        }
        if self
            .browser_admin_socket
            .as_ref()
            .is_some_and(|path| !path.is_absolute() || self.identity_key_file.is_none())
        {
            return Err("invalid browser operator socket settings");
        }
        checklist_domain::identity::Origin::parse(&self.browser_web_origin)
            .map_err(|_| "invalid browser web origin")?;
        Ok(())
    }
}
