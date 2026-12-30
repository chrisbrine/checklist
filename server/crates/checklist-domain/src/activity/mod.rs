//! Pure work-health settings and deadline decisions.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    pub inactivity_minutes: u16,
    pub response_grace_minutes: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            inactivity_minutes: 20,
            response_grace_minutes: 20,
        }
    }
}

impl Settings {
    pub fn is_valid(self) -> bool {
        (1..=10_080).contains(&self.inactivity_minutes)
            && (1..=10_080).contains(&self.response_grace_minutes)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Advisory {
    Inactive,
    Paused,
    Current,
    Request,
    AwaitingResponse,
    NoResponse,
    ReportedWait,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Check {
    Idle {
        since: i64,
    },
    Requested {
        deadline: i64,
        silence_recorded: bool,
    },
    ReportedWait {
        since: i64,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Assessment {
    pub advisory: Advisory,
    pub next_check: Option<i64>,
    pub attention: bool,
}

pub fn assess(settings: Settings, eligible: bool, check: Check, now: i64) -> Assessment {
    if !eligible {
        return Assessment {
            advisory: Advisory::Inactive,
            next_check: None,
            attention: false,
        };
    }
    if !settings.enabled {
        return Assessment {
            advisory: Advisory::Paused,
            next_check: None,
            attention: false,
        };
    }
    let interval = i64::from(settings.inactivity_minutes) * 60;
    let (advisory, next_check, attention) = match check {
        Check::Idle { since } => {
            let due = since.saturating_add(interval);
            if now >= due {
                (Advisory::Request, None, false)
            } else {
                (Advisory::Current, Some(due), false)
            }
        }
        Check::Requested {
            deadline,
            silence_recorded,
        } => {
            if silence_recorded || now >= deadline {
                (Advisory::NoResponse, None, true)
            } else {
                (Advisory::AwaitingResponse, Some(deadline), false)
            }
        }
        Check::ReportedWait { since } => {
            let due = since.saturating_add(interval);
            (
                Advisory::ReportedWait,
                (now < due).then_some(due),
                now >= due,
            )
        }
    };
    Assessment {
        advisory,
        next_check,
        attention,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_cross_the_exact_configured_boundaries() {
        let settings = Settings {
            enabled: true,
            inactivity_minutes: 15,
            response_grace_minutes: 2,
        };
        let idle = Check::Idle { since: 100 };
        assert_eq!(assess(settings, true, idle, 999).next_check, Some(1000));
        assert_eq!(
            assess(settings, true, idle, 1000).advisory,
            Advisory::Request
        );
        let requested = Check::Requested {
            deadline: 1120,
            silence_recorded: false,
        };
        assert_eq!(
            assess(settings, true, requested, 1119).advisory,
            Advisory::AwaitingResponse
        );
        assert_eq!(
            assess(settings, true, requested, 1120).advisory,
            Advisory::NoResponse
        );
        assert_eq!(
            assess(settings, false, requested, 1200).advisory,
            Advisory::Inactive
        );
        let wait = Check::ReportedWait { since: 100 };
        assert_eq!(
            assess(settings, true, wait, 999),
            Assessment {
                advisory: Advisory::ReportedWait,
                next_check: Some(1000),
                attention: false,
            }
        );
        assert_eq!(
            assess(settings, true, wait, 1000),
            Assessment {
                advisory: Advisory::ReportedWait,
                next_check: None,
                attention: true,
            }
        );
        assert_eq!(assess(settings, true, wait, 5000).next_check, None);
        assert!(settings.is_valid());
    }
}
