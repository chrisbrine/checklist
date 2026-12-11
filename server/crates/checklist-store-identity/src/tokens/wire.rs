use checklist_domain::identity::{Audience, decode_secret, encode_secret};
use checklist_store_core::AuthError;
use uuid::Uuid;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum TokenKind {
    Access,
    Refresh,
}

impl TokenKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Access => "access",
            Self::Refresh => "refresh",
        }
    }
}

pub(super) struct Presented {
    pub(super) audience: Audience,
    pub(super) kind: TokenKind,
    pub(super) id: Uuid,
    pub(super) secret: [u8; 32],
}

impl Presented {
    pub(super) fn parse(wire: &str, expected: TokenKind) -> Result<Self, AuthError> {
        let mut parts = wire.split('.');
        let audience = match parts.next() {
            Some("owner") => Audience::Owner,
            Some("machine") => Audience::Machine,
            Some("agent") => Audience::Agent,
            Some("browser") => Audience::Browser,
            _ => return Err(AuthError::Unauthenticated),
        };
        let kind = parts.next();
        let id = parts.next().ok_or(AuthError::Unauthenticated)?;
        let secret = parts.next().ok_or(AuthError::Unauthenticated)?;
        let parsed_id = Uuid::parse_str(id).map_err(|_| AuthError::Unauthenticated)?;
        if kind != Some(expected.as_str()) || id != parsed_id.to_string() || parts.next().is_some()
        {
            return Err(AuthError::Unauthenticated);
        }
        Ok(Self {
            audience,
            kind: expected,
            id: parsed_id,
            secret: decode_secret(secret).map_err(|_| AuthError::Unauthenticated)?,
        })
    }

    pub(super) fn purpose(&self) -> String {
        format!("token:{}:{}", self.audience.as_str(), self.kind.as_str())
    }

    pub(super) fn wire(&self) -> String {
        format!(
            "{}.{}.{}.{}",
            self.audience.as_str(),
            self.kind.as_str(),
            self.id,
            encode_secret(&self.secret)
        )
    }
}
