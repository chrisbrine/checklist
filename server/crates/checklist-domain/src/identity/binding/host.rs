use super::InvalidIdentity;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Physical host display metadata from an owner proof or authenticated machine.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MachineHost {
    pub computer_id: Uuid,
    pub name: String,
    pub platform: MachinePlatform,
}

impl MachineHost {
    pub fn to_report_header(&self) -> Result<String, InvalidIdentity> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| InvalidIdentity)?;
        Ok(URL_SAFE_NO_PAD.encode(bytes))
    }

    pub fn from_report_header(value: &str) -> Result<Self, InvalidIdentity> {
        if value.len() > 4096 {
            return Err(InvalidIdentity);
        }
        let bytes = URL_SAFE_NO_PAD.decode(value).map_err(|_| InvalidIdentity)?;
        let host: Self = serde_json::from_slice(&bytes).map_err(|_| InvalidIdentity)?;
        host.validate()?;
        Ok(host)
    }

    pub fn validate(&self) -> Result<(), InvalidIdentity> {
        if self.computer_id.is_nil() {
            return Err(InvalidIdentity);
        }
        Self::validate_name(&self.name)
    }

    pub fn validate_name(name: &str) -> Result<(), InvalidIdentity> {
        if name.trim().is_empty()
            || name.chars().count() > 128
            || name.chars().any(char::is_control)
        {
            return Err(InvalidIdentity);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MachinePlatform {
    Macos,
    Linux,
}

impl MachinePlatform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Macos => "macos",
            Self::Linux => "linux",
        }
    }
}
