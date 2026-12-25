use super::*;
use crate::admission::Caller;

const PROBE: &str = "checklist-probe";
const PROJECT: &str = "/v1/projects/p1_616263";

fn probe_config() -> Config {
    Config {
        probe_login: Some(PROBE.into()),
        ..config()
    }
}

fn probe_headers() -> HeaderMap {
    let mut headers = headers();
    headers.insert("x-checklist-verified-user", HeaderValue::from_static(PROBE));
    headers
}

fn read(config: &Config, headers: &HeaderMap, target: &str) -> Result<Caller, StatusCode> {
    let uri: Uri = target.parse().unwrap();
    admission::read(&Method::GET, &uri, headers, config).map(|read| read.caller)
}

#[test]
fn probe_login_reads_only_the_fixed_diagnostic_routes() {
    let config = probe_config();
    let headers = probe_headers();
    for target in [
        "/v1/web/session".to_owned(),
        "/v1/workspace/bootstrap".to_owned(),
        "/v1/projects".to_owned(),
        format!("{PROJECT}/tickets?limit=1"),
        format!("{PROJECT}/epics?limit=1"),
    ] {
        assert_eq!(
            read(&config, &headers, &target),
            Ok(Caller::Probe),
            "{target}"
        );
    }
    for target in [
        "/v1/events".to_owned(),
        "/v1/workspace".to_owned(),
        "/v1/agents".to_owned(),
        format!("{PROJECT}/triages"),
        format!("{PROJECT}/policy"),
        format!("{PROJECT}/tickets/CL-1"),
        format!("{PROJECT}/history"),
        format!("{PROJECT}/media/types"),
        format!("{PROJECT}/media/rounds"),
        format!("{PROJECT}/media/rounds/r"),
        format!("{PROJECT}/media/rounds/r/items"),
        format!("{PROJECT}/media/rounds/r/counts"),
        format!("{PROJECT}/media/rounds/r/items/i"),
        format!("{PROJECT}/media/rounds/r/items/i/examples"),
    ] {
        assert_eq!(
            read(&config, &headers, &target),
            Err(StatusCode::FORBIDDEN),
            "{target}"
        );
    }
    assert_eq!(
        read(&config, &super::headers(), "/v1/events"),
        Ok(Caller::Owner)
    );
}

#[test]
fn probe_login_is_refused_unless_configured_and_never_writes_or_reads_media() {
    let headers = probe_headers();
    assert_eq!(
        read(&config(), &headers, "/v1/web/session"),
        Err(StatusCode::FORBIDDEN)
    );
    let mut config = probe_config();
    config.allow_owner_writes = true;
    let mut write = headers.clone();
    write.insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
    write.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    assert_eq!(
        admission::owner_write(&write, &config),
        Err(StatusCode::FORBIDDEN)
    );
    assert_eq!(
        admission::browser_peer(&headers, &config),
        Err(StatusCode::FORBIDDEN)
    );
}

#[test]
fn configured_probe_login_must_differ_from_the_owner_login() {
    for (probe, valid) in [
        (PROBE, true),
        (LOGIN, false),
        ("two words", false),
        ("", false),
    ] {
        let config = Config {
            probe_login: Some(probe.into()),
            ..config()
        };
        assert_eq!(config.identity_valid(), valid, "{probe}");
    }
    assert!(config().identity_valid());
}

#[test]
fn a_new_probe_session_revokes_the_previous_one_and_leaves_owner_sessions() {
    let sessions = Sessions::default();
    let (owner, owner_session) = sessions.establish(None, LOGIN, false).unwrap();
    let (first, first_session) = sessions.establish(None, PROBE, true).unwrap();
    let (second, _) = sessions.establish(None, PROBE, true).unwrap();
    assert!(first_session.revoked.is_cancelled());
    assert_eq!(
        sessions.get(Some(&first), PROBE, true).err(),
        Some(StatusCode::UNAUTHORIZED)
    );
    assert!(sessions.get(Some(&second), PROBE, true).is_ok());
    assert!(sessions.get(Some(&owner), LOGIN, true).is_ok());
    assert!(!owner_session.revoked.is_cancelled());
    assert_eq!(
        sessions.get(Some(&second), LOGIN, true).err(),
        Some(StatusCode::FORBIDDEN)
    );
}
