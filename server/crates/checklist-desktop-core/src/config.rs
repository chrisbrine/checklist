//! Validated desktop application configuration: pinned HTTPS origin, explicit transfer-origin
//! allowlist, update stream, and window geometry.

use crate::error::{DesktopError, DesktopResult};
use checklist_domain::identity::Origin;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MIN_WINDOW_WIDTH: u32 = 480;
pub const MIN_WINDOW_HEIGHT: u32 = 360;
pub const MAX_WINDOW_EDGE: u32 = 16_384;
pub const DEFAULT_WINDOW_WIDTH: u32 = 1_200;
pub const DEFAULT_WINDOW_HEIGHT: u32 = 820;
const MAX_TRANSFER_ORIGINS: usize = 8;

/// Release channel used by the desktop in-app auto-updater (`CL-1038` / `CL-1040`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStream {
    Testing,
    #[default]
    Nightly,
}

impl UpdateStream {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Testing => "testing",
            Self::Nightly => "nightly",
        }
    }

    pub fn parse(value: &str) -> DesktopResult<Self> {
        match value {
            "testing" => Ok(Self::Testing),
            "nightly" => Ok(Self::Nightly),
            _ => Err(DesktopError::InvalidConfig(
                "update stream must be testing or nightly",
            )),
        }
    }
}

/// Persisted main desktop window geometry bounded to valid display dimensions.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowGeometry {
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(default)]
    pub maximized: bool,
}

impl Default for WindowGeometry {
    fn default() -> Self {
        Self {
            width: DEFAULT_WINDOW_WIDTH,
            height: DEFAULT_WINDOW_HEIGHT,
            x: None,
            y: None,
            maximized: false,
        }
    }
}

impl WindowGeometry {
    pub fn validate(self) -> DesktopResult<Self> {
        if !(MIN_WINDOW_WIDTH..=MAX_WINDOW_EDGE).contains(&self.width) {
            return Err(DesktopError::InvalidConfig("window width out of bounds"));
        }
        if !(MIN_WINDOW_HEIGHT..=MAX_WINDOW_EDGE).contains(&self.height) {
            return Err(DesktopError::InvalidConfig("window height out of bounds"));
        }
        Ok(self)
    }
}

/// Platform-generic desktop application settings pinned to a single canonical HTTPS Checklist origin.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    server_origin: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    transfer_origins: Vec<String>,
    #[serde(default)]
    update_stream: UpdateStream,
    #[serde(default)]
    window: WindowGeometry,
}

impl AppConfig {
    pub fn new(
        server_origin: &str,
        update_stream: UpdateStream,
        window: WindowGeometry,
    ) -> DesktopResult<Self> {
        let config = Self {
            server_origin: server_origin.to_owned(),
            transfer_origins: Vec::new(),
            update_stream,
            window,
        };
        config.validate()?;
        Ok(config)
    }

    /// Re-validate every invariant after deserialization or user mutation.
    pub fn validate(&self) -> DesktopResult<()> {
        let _ = parse_pinned_origin(&self.server_origin)?;
        validate_transfer_origins(&self.transfer_origins)?;
        let _ = self.window.validate()?;
        Ok(())
    }

    pub fn origin(&self) -> &str {
        &self.server_origin
    }

    pub fn parsed_origin(&self) -> DesktopResult<Url> {
        parse_pinned_origin(&self.server_origin)
    }

    pub fn transfer_origins(&self) -> &[String] {
        &self.transfer_origins
    }

    pub fn allows_transfer_origin(&self, url: &Url) -> bool {
        let actual = url.origin().ascii_serialization();
        actual == self.server_origin
            || self.transfer_origins.iter().any(|allowed| allowed == &actual)
    }

    pub fn update_stream(&self) -> UpdateStream {
        self.update_stream
    }

    pub fn window(&self) -> WindowGeometry {
        self.window
    }

    pub fn with_transfer_origins(&self, origins: Vec<String>) -> DesktopResult<Self> {
        validate_transfer_origins(&origins)?;
        Ok(Self {
            server_origin: self.server_origin.clone(),
            transfer_origins: origins,
            update_stream: self.update_stream,
            window: self.window,
        })
    }

    pub fn with_update_stream(&self, update_stream: UpdateStream) -> Self {
        Self {
            server_origin: self.server_origin.clone(),
            transfer_origins: self.transfer_origins.clone(),
            update_stream,
            window: self.window,
        }
    }

    pub fn with_window(&self, window: WindowGeometry) -> DesktopResult<Self> {
        let valid = window.validate()?;
        Ok(Self {
            server_origin: self.server_origin.clone(),
            transfer_origins: self.transfer_origins.clone(),
            update_stream: self.update_stream,
            window: valid,
        })
    }
}

fn validate_transfer_origins(origins: &[String]) -> DesktopResult<()> {
    if origins.len() > MAX_TRANSFER_ORIGINS {
        return Err(DesktopError::InvalidConfig(
            "too many configured transfer origins",
        ));
    }
    let mut seen = BTreeSet::new();
    for origin in origins {
        let _ = parse_pinned_origin(origin)?;
        if !seen.insert(origin.as_str()) {
            return Err(DesktopError::InvalidConfig("duplicate transfer origin"));
        }
    }
    Ok(())
}

/// Parse and enforce a canonical HTTPS Checklist origin with no path, query, fragment, or userinfo.
pub fn parse_pinned_origin(origin: &str) -> DesktopResult<Url> {
    let invalid = DesktopError::InvalidOrigin("expected a canonical HTTPS server origin");
    Origin::parse(origin).map_err(|_| invalid.clone())?;
    let url = Url::parse(origin).map_err(|_| invalid.clone())?;
    if url.scheme() != "https" || url.origin().ascii_serialization() != origin {
        return Err(invalid);
    }
    Ok(url)
}
