use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};

use crate::{Args, Failure, admission, config::Config, run, sessions::Sessions, wire};

const HOST: &str = "checklist-web.nalgrove.home.arpa:8444";
const ORIGIN: &str = "https://checklist-web.nalgrove.home.arpa:8444";
const LOGIN: &str = "Example";
const EDGE: &str = "illustrative-non-secret-edge-token";

pub(crate) fn config() -> Config {
    Config {
        allow_owner_writes: false,
        #[cfg(feature = "difftest-fixture")]
        fixture_api_origin: None,
        object_server_addr: None,
        object_authority: None,
        object_ca_path: None,
        spool_dir: None,
        listen_addr: "172.24.0.2:8080".parse().unwrap(),
        operator_listen_addr: None,
        caddy_peer_ip: "172.24.0.3".parse().unwrap(),
        edge_token_file: "/edge".into(),
        expected_browser_host: HOST.into(),
        expected_browser_origin: ORIGIN.into(),
        expected_login: LOGIN.into(),
        probe_login: None,
        api_dial_addr: "172.25.0.2:8443".parse().unwrap(),
        api_sni_host: "checklist.nalgrove.home.arpa".into(),
        api_authority: "checklist.nalgrove.home.arpa:8443".into(),
        api_ca_file: "/ca".into(),
        state_dir: "/state".into(),
        issuer_id: "fb210451-3180-46a6-9068-a2ecfbce05d0".into(),
    }
}

fn headers() -> HeaderMap {
    [
        ("host", HOST),
        ("x-checklist-edge-token", EDGE),
        ("x-checklist-verified-origin", ORIGIN),
        ("x-checklist-verified-user", LOGIN),
        ("sec-fetch-site", "same-origin"),
        ("sec-fetch-mode", "cors"),
        ("sec-fetch-dest", "empty"),
    ]
    .into_iter()
    .map(|(name, value)| {
        (
            header::HeaderName::from_static(name),
            HeaderValue::from_static(value),
        )
    })
    .collect()
}

#[tokio::test]
async fn refuses_an_unreadable_configuration_before_opening_state() {
    let args = Args::command()
        .try_get_matches_from(["checklist-web-gateway", "--config", "/"])
        .map(Args::matches)
        .unwrap();
    let outcome = run(args).await;
    assert!(matches!(outcome, Err(Failure("cannot read configuration"))));
}

#[test]
fn requires_exact_singleton_edge_and_browser_inputs() {
    let config = config();
    let uri = Uri::from_static("/v1/web/session");
    let mut headers = headers();
    assert!(admission::edge(&headers, &config, EDGE.as_bytes()).is_ok());
    assert!(admission::read(&Method::GET, &uri, &headers, &config).is_ok());
    headers.append("x-checklist-edge-token", HeaderValue::from_static(EDGE));
    assert_eq!(
        admission::edge(&headers, &config, EDGE.as_bytes()).err(),
        Some(StatusCode::FORBIDDEN)
    );
    let refused = [
        ("origin", "null"),
        ("x-checklist-verified-user", "example"),
        ("sec-fetch-site", "same-site"),
        ("sec-fetch-dest", "document"),
        ("sec-fetch-mode", "no-cors"),
        ("x-http-method-override", "POST"),
    ];
    for (name, value) in refused {
        let mut headers = self::headers();
        headers.insert(name, HeaderValue::from_static(value));
        assert_eq!(
            admission::read(&Method::GET, &uri, &headers, &config).err(),
            Some(StatusCode::FORBIDDEN),
            "{name}"
        );
    }
}

#[test]
fn closes_native_families_and_admits_only_exact_read_pairs() {
    let config = config();
    let headers = headers();
    let results = [
        (Method::POST, "/mcp", StatusCode::FORBIDDEN),
        (
            Method::GET,
            "/v1/auth/browser/pair/challenge",
            StatusCode::FORBIDDEN,
        ),
        (Method::POST, "/v1/commands/create", StatusCode::FORBIDDEN),
        (
            Method::POST,
            "/v1/command-admissions",
            StatusCode::FORBIDDEN,
        ),
        (Method::GET, "/v1/workspace", StatusCode::BAD_REQUEST),
        (Method::GET, "/v1/backups/state", StatusCode::FORBIDDEN),
        (Method::POST, "/v1/projects", StatusCode::FORBIDDEN),
        (Method::GET, "/v1/Projects", StatusCode::NOT_FOUND),
        (
            Method::GET,
            "/v1/projects/a.b/tickets",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::GET,
            "/v1/projects/proj_1/tickets",
            StatusCode::NOT_FOUND,
        ),
        (
            Method::GET,
            "/v1/projects?token=ignore",
            StatusCode::BAD_REQUEST,
        ),
        (
            Method::GET,
            "/v1/projects/p1_6f6e65/tickets?limit=101",
            StatusCode::BAD_REQUEST,
        ),
        (
            Method::GET,
            "/v1/projects/p1_6f6e65/tickets?limit=1&limit=2",
            StatusCode::BAD_REQUEST,
        ),
        (
            Method::GET,
            "/v1/events?cursor=%2funsafe",
            StatusCode::BAD_REQUEST,
        ),
    ];
    assert_read_denials(&config, &headers, results);
}

/// CL-592: the project list continues from its opaque cursor; it takes no
/// other query, and Bootstrap takes none.
#[test]
fn project_list_admits_only_its_continuation_cursor() {
    let config = config();
    let headers = headers();
    let uri = "/v1/projects?cursor=next_page".parse().unwrap();
    let read = admission::read(&Method::GET, &uri, &headers, &config).unwrap();
    assert_eq!(read.query, [("cursor".to_owned(), "next_page".to_owned())]);
    let results = [
        (Method::GET, "/v1/projects?limit=1", StatusCode::BAD_REQUEST),
        (
            Method::GET,
            "/v1/workspace/bootstrap?cursor=next_page",
            StatusCode::BAD_REQUEST,
        ),
    ];
    assert_read_denials(&config, &headers, results);
}

fn assert_read_denials(
    config: &Config,
    headers: &HeaderMap,
    results: impl IntoIterator<Item = (Method, &'static str, StatusCode)>,
) {
    for (method, path, expected) in results {
        let uri = path.parse().unwrap();
        assert_eq!(
            admission::read(&method, &uri, headers, config).err(),
            Some(expected),
            "{path}"
        );
    }
}

#[test]
fn admits_exact_project_reads_and_bounded_ticket_and_replay_queries() {
    let config = config();
    let headers = headers();
    let dotted = checklist_domain::browser_selector::encode("project.dotted/v1").unwrap();
    let dotted_path = format!("/v1/projects/{dotted}/tickets?limit=50&cursor=abc");
    for path in [
        "/v1/projects",
        "/v1/workspace/bootstrap",
        "/v1/projects/p1_70726f6a5f31/tickets?limit=50&cursor=abc",
        dotted_path.as_str(),
        "/v1/events?cursor=abc",
    ] {
        let uri = path.parse().unwrap();
        assert!(
            admission::read(&Method::GET, &uri, &headers, &config).is_ok(),
            "{path}"
        );
    }
}

#[test]
fn rejects_path_aliases_and_ambiguous_session_or_cursor_inputs() {
    for path in [
        "/v1/projects/",
        "/v1//projects",
        "/v1/./projects",
        "/x/../v1/projects",
        "/v1/projects/a%2Fb/tickets",
    ] {
        assert!(!admission::target_valid(&path.parse().unwrap()), "{path}");
    }
    let config = config();
    let mut headers = headers();
    headers.insert("last-event-id", HeaderValue::from_static("cursor-1"));
    let with_cursor = Uri::from_static("/v1/events?cursor=cursor-2");
    assert_eq!(
        admission::read(&Method::GET, &with_cursor, &headers, &config).err(),
        Some(StatusCode::FORBIDDEN)
    );
    let uri = Uri::from_static("/v1/events");
    assert!(admission::read(&Method::GET, &uri, &headers, &config).is_ok());
    let cookie = HeaderValue::from_str(&format!(
        "{}={}",
        admission::SESSION_COOKIE,
        wire::random::<32>().unwrap()
    ))
    .unwrap();
    headers.append(header::COOKIE, cookie.clone());
    headers.append(header::COOKIE, cookie);
    assert_eq!(
        admission::read(&Method::GET, &uri, &headers, &config).err(),
        Some(StatusCode::FORBIDDEN)
    );
}

#[test]
fn reuses_only_active_same_login_sessions_and_fails_closed_at_capacity() {
    let sessions = Sessions::default();
    let (cookie, session) = sessions.establish(None, LOGIN, false).unwrap();
    let reused = sessions.establish(Some(&cookie), LOGIN, false).unwrap();
    assert_eq!(reused.0, cookie);
    assert_eq!(reused.1.csrf, session.csrf);
    assert!(wire::opaque(&cookie, 32) && wire::opaque(&session.csrf, 32));
    assert!(wire::opaque(&session.upstream_id, 16));
    assert_ne!(cookie, session.csrf);
    assert_eq!(
        sessions.establish(Some(&cookie), "Other", false).err(),
        Some(StatusCode::FORBIDDEN)
    );
    let expiry = session.expiry();
    assert!(sessions.get(Some(&cookie), LOGIN, false).is_ok());
    assert_eq!(session.expiry(), expiry);
    for _ in 1..64 {
        assert!(sessions.establish(None, LOGIN, false).is_ok());
    }
    assert_eq!(
        sessions.establish(None, LOGIN, false).err(),
        Some(StatusCode::TOO_MANY_REQUESTS)
    );
    session.revoked.cancel();
    assert_eq!(
        sessions.get(Some(&cookie), LOGIN, true).err(),
        Some(StatusCode::UNAUTHORIZED)
    );
    assert_ne!(
        sessions.establish(Some(&cookie), LOGIN, false).unwrap().0,
        cookie
    );
}

#[test]
fn validates_dedicated_port_browser_host_and_rejects_default_or_zero_port() {
    assert!(crate::config::browser_host(HOST));
    assert!(crate::config::browser_host(
        "checklist-web.nalgrove.home.arpa"
    ));
    assert!(!crate::config::browser_host(
        "checklist-web.nalgrove.home.arpa:443"
    ));
    assert!(!crate::config::browser_host(
        "checklist-web.nalgrove.home.arpa:0"
    ));
    assert!(!crate::config::browser_host(
        "checklist-web.nalgrove.home.arpa:08444"
    ));
}

#[test]
fn admits_exact_integrations_read_and_refuses_setup_check_and_app_flow_routes() {
    let (config, headers) = (config(), headers());
    for path in [
        "/v1/integrations",
        "/v1/integrations?limit=25",
        "/v1/integrations?limit=50&cursor=cHJvai1hfGxpbmstMQ",
    ] {
        let uri: Uri = path.parse().unwrap();
        assert!(admission::target_valid(&uri), "{path}");
        let read = admission::read(&Method::GET, &uri, &headers, &config).unwrap();
        assert_eq!(read.path, "/v1/integrations");
    }
    let (bad, forb, nf) = (
        StatusCode::BAD_REQUEST,
        StatusCode::FORBIDDEN,
        StatusCode::NOT_FOUND,
    );
    assert_read_denials(
        &config,
        &headers,
        [
            (Method::GET, "/v1/integrations?limit=0", bad),
            (Method::GET, "/v1/integrations?limit=51", bad),
            (Method::GET, "/v1/integrations?provider_id=github", bad),
            (Method::GET, "/v1/integrations?cursor=bad|pipe", bad),
            (Method::POST, "/v1/integrations", forb),
            (Method::POST, "/v1/integrations/credentials/stage", forb),
            (Method::POST, "/v1/commands/integration_check_start", forb),
            (Method::POST, "/v1/integrations/app-flow/start", forb),
            (Method::POST, "/v1/integrations/webhooks/gitea/link-1", forb),
            (Method::GET, "/v1/integrations/credentials/stage", nf),
            (Method::GET, "/v1/integrations/app-flow/start", nf),
            (Method::GET, "/v1/queries/integration_list", forb),
        ],
    );
}

#[test]
fn refuses_probe_identity_on_integrations_route() {
    let mut probe_cfg = config();
    probe_cfg.probe_login = Some("Probe".into());
    let mut probe_headers = headers();
    probe_headers.insert(
        "x-checklist-verified-user",
        HeaderValue::from_static("Probe"),
    );
    let uri = Uri::from_static("/v1/integrations");
    assert_eq!(
        admission::read(&Method::GET, &uri, &probe_headers, &probe_cfg).err(),
        Some(StatusCode::FORBIDDEN)
    );
}

#[path = "tests_m2.rs"]
mod m2;

#[path = "tests_owner.rs"]
mod owner;

#[path = "tests_probe.rs"]
mod probe;
