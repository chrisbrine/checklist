use anyhow::{Result, ensure};
use checklist_client_transport::Error;
use checklist_desktop_core::DesktopError;
use reqwest::StatusCode;
use std::{fmt, time::Duration};

pub const RETRY: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Issue {
    Locked,
    Offline,
    InvalidReply,
    Certificate,
    Identity,
    Key,
    Access,
    Local,
}

impl Issue {
    pub fn message(self) -> &'static str {
        match self {
            Self::Locked => "Waiting for this device to unlock to reconnect.",
            Self::Offline => "Checklist is offline. Saved drafts and pending actions are safe.",
            Self::InvalidReply => "The server response was incomplete. Saved work is unchanged.",
            Self::Certificate => {
                "The server certificate could not be verified. Check its trust settings before reconnecting."
            }
            Self::Identity => {
                "This server does not match the paired installation. Check the address before reconnecting."
            }
            Self::Key => "The device signing key is unavailable. Unlock the device and retry.",
            Self::Access => "Access was refused. Check your device approval before reconnecting.",
            Self::Local => {
                "Checklist could not open this workspace. Check server access and local storage."
            }
        }
    }

    pub fn automatic(self) -> bool {
        matches!(self, Self::Offline | Self::InvalidReply)
    }

    fn transport(error: &Error) -> Self {
        match error {
            Error::Network | Error::Unknown(_) => Self::Offline,
            Error::Http(StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS) => {
                Self::Offline
            }
            Error::Http(s) if s.is_server_error() => Self::Offline,
            Error::Http(StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED) => Self::Access,
            Error::Protocol(_) => Self::InvalidReply,
            _ => Self::Local,
        }
    }

    pub fn classify(error: &anyhow::Error) -> Self {
        for cause in error.chain() {
            if let Some(issue) = cause.downcast_ref::<Self>() {
                return *issue;
            }
            if let Some(e) = cause.downcast_ref::<DesktopError>() {
                return match e {
                    DesktopError::Transport(t) => Self::transport(t),
                    DesktopError::InvalidOrigin(_) => Self::Identity,
                    DesktopError::KeyStore(_) => Self::Key,
                    _ => Self::Local,
                };
            }
            if let Some(t) = cause.downcast_ref::<Error>() {
                return Self::transport(t);
            }
            if let Some(e) = cause.downcast_ref::<reqwest::Error>() {
                return network(e);
            }
        }
        Self::Local
    }
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}
impl std::error::Error for Issue {}

fn network(error: &reqwest::Error) -> Issue {
    use std::error::Error as _;
    let mut next = error.source();
    while let Some(e) = next {
        if let Some(io) = e.downcast_ref::<std::io::Error>()
            && let Some(inner) = io.get_ref()
        {
            next = Some(inner);
            continue;
        }
        if let Some(tls) = e.downcast_ref::<rustls::Error>() {
            return match tls {
                rustls::Error::InvalidCertificate(_)
                | rustls::Error::NoCertificatesPresented
                | rustls::Error::UnsupportedNameType => Issue::Certificate,
                _ => Issue::Offline,
            };
        }
        next = e.source();
    }
    Issue::Offline
}

// Probe with the pinned, non-redirecting HTTPS client before releasing owner
// credentials. Preserve the TLS cause before transport erases it to Network.
pub async fn service<T: serde::de::DeserializeOwned>(session: &crate::auth::Session) -> Result<T> {
    let origin = session.transport.origin();
    ensure!(origin == session.state.config().origin(), Issue::Identity);
    let response = session
        .clients
        .single_use
        .get(format!("{origin}/v1/service"))
        .timeout(RETRY)
        .send()
        .await?;
    let status = response.status();
    ensure!(!status.is_redirection(), Issue::Identity);
    ensure!(status == StatusCode::OK, Error::Http(status));
    let reply = checklist_client_transport::http::read_json(response).await?;
    // Match read_success while keeping the TLS error classification above.
    // A present but malformed data field must never fall back to outer fields.
    T::deserialize(reply.get("data").unwrap_or(&reply)).map_err(|_| Issue::InvalidReply.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::Session, smoke, tests::storage};
    use std::sync::Arc;

    fn unpaired(origin: &str, ca: Option<String>) -> Session {
        let (state, keys) = storage::create(storage::profile(), origin);
        Session::new(state, Arc::new(keys), ca).unwrap()
    }

    #[tokio::test]
    async fn actual_tls_refusal_and_interrupted_handshake_are_distinct() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mock = smoke::launch(None).await.unwrap();
        let other = smoke::launch(None).await.unwrap();
        let mut session = unpaired(&mock.origin, Some(other.roots));
        let error = session.connect(Some(mock.pair)).await.unwrap_err();
        assert_eq!(Issue::classify(&error), Issue::Certificate);
        assert!(
            session
                .state
                .load::<serde_json::Value>("binding")
                .unwrap()
                .is_none()
        );
        let server = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let origin = format!("https://{}", server.local_addr().unwrap());
        let disconnect = tokio::spawn(async move {
            drop(server.accept().await.unwrap());
        });
        let mut session = unpaired(&origin, None);
        let error = session.connect(None).await.unwrap_err();
        disconnect.await.unwrap();
        assert_eq!(Issue::classify(&error), Issue::Offline);
    }

    #[test]
    fn transient_http_rejections_retry_but_authorization_refusals_pause() {
        for code in [408, 429, 503, 401, 403] {
            let status = StatusCode::from_u16(code).unwrap();
            let issue = Issue::classify(&Error::Http(status).into());
            if matches!(code, 401 | 403) {
                assert_eq!(issue, Issue::Access);
                assert!(!issue.automatic());
            } else {
                assert_eq!(issue, Issue::Offline);
                assert!(issue.automatic());
            }
        }
    }

    #[test]
    fn no_unattended_credential_or_trust_retries() {
        for issue in [
            Issue::Certificate,
            Issue::Identity,
            Issue::Access,
            Issue::Locked,
            Issue::Key,
        ] {
            assert!(!issue.automatic());
            assert_eq!(
                Issue::classify(&anyhow::Error::new(issue).context("startup")),
                issue
            );
        }
        let invalid = DesktopError::Transport(Error::Protocol("invalid response"));
        assert_eq!(Issue::classify(&invalid.into()), Issue::InvalidReply);
        assert_eq!(
            Issue::classify(&DesktopError::KeyStore("missing").into()),
            Issue::Key
        );
        assert_eq!(
            Issue::classify(&DesktopError::InvalidOrigin("different").into()),
            Issue::Identity
        );
    }
}
