//! Shared helpers for `checklist-integration-edge` integration tests.

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use axum_server::Handle;
use axum_server::tls_rustls::RustlsConfig;
use checklist_integration_core::{
    ApiVersionPin, CredentialKind, DisplayNoun, ExternalActor, ExternalAttachmentRef, ExternalItem,
    ExternalScope, ExternalVisibility, FakeAttachmentBehavior, FakeCredentialBehavior,
    FakeIssueSource, FakeItemRecord, FakeSourceConfig, HostMode, IntegrationProviderManifest,
    IntegrationProviderRegistry, NormalizedExternalState, ProviderActionDescriptor,
    ProviderCapabilities, ProviderCategory, ProviderHostConfig, REGISTRY_VERSION, RateLimitHints,
    SetupMethodDescriptor, SetupMethodKind, ValidatedAccount,
};
use checklist_integration_edge::{
    AppFlowExchanger, BridgeSecret, EdgeClientConfig, EdgeService, EdgeServiceParts, EgressConfig,
    EgressHttpClient, IntegrationEdgeClient, IntegrationKeyRing, RateLimitScheduler,
    VaultSecretResolver, serve_edge,
};
use time::OffsetDateTime;
use uuid::Uuid;

pub(crate) fn sample_manifest(
    id: &str,
    default_host: &str,
    mode: HostMode,
) -> IntegrationProviderManifest {
    let templates = match mode {
        HostMode::Fixed => vec![default_host.to_owned(), format!("files.{default_host}")],
        HostMode::Configurable => vec!["{host}".to_owned()],
    };
    let (item_noun, scope_noun) = sample_nouns();
    IntegrationProviderManifest {
        id: id.to_owned(),
        registry_version: REGISTRY_VERSION,
        adapter_version: "0.1.0".to_owned(),
        enabled: true,
        display_name: id.to_owned(),
        summary: format!("Issues from {id}"),
        category: ProviderCategory::CodeHost,
        item_noun,
        scope_noun,
        scope_placeholder: "owner/repo".into(),
        default_triage_name: format!("{id} issues"),
        host: ProviderHostConfig {
            mode,
            default_host: Some(default_host.into()),
        },
        host_allowlist_templates: templates,
        api_version_pin: ApiVersionPin {
            header_name: Some("X-Test-Api-Version".into()),
            version_value: "2026-01-01".into(),
        },
        credential_kinds: vec![
            CredentialKind::FineGrainedPat,
            CredentialKind::GithubAppInstallation,
            CredentialKind::VaultReference,
        ],
        capabilities: sample_capabilities(),
        setup_methods: sample_setup_methods(),
        actions: sample_actions(),
        state_labels: sample_state_labels(),
        rate_limit_hints: sample_rate_limit_hints(),
    }
}

fn sample_nouns() -> (DisplayNoun, DisplayNoun) {
    (
        DisplayNoun {
            singular: "issue".into(),
            plural: "issues".into(),
        },
        DisplayNoun {
            singular: "repository".into(),
            plural: "repositories".into(),
        },
    )
}

fn sample_actions() -> Vec<ProviderActionDescriptor> {
    vec![ProviderActionDescriptor {
        id: "close_on_done".into(),
        label: "Close when Done".into(),
        help: "Closes the external issue when done.".into(),
        default_enabled: true,
    }]
}

fn sample_state_labels() -> BTreeMap<NormalizedExternalState, String> {
    NormalizedExternalState::ALL
        .into_iter()
        .map(|s| (s, s.default_label().to_owned()))
        .collect()
}

fn sample_rate_limit_hints() -> RateLimitHints {
    RateLimitHints {
        max_concurrent_requests: 2,
        default_page_size: 25,
        supports_etag: true,
        respects_retry_after: true,
        reset_header: Some("X-RateLimit-Reset".into()),
    }
}

fn sample_capabilities() -> ProviderCapabilities {
    ProviderCapabilities {
        intake: true,
        full_fetch: true,
        attachments: true,
        comment: true,
        close: true,
        reopen: true,
        conditional_etag: true,
        ..ProviderCapabilities::default()
    }
}

fn sample_setup_methods() -> Vec<SetupMethodDescriptor> {
    vec![
        SetupMethodDescriptor {
            kind: SetupMethodKind::Token,
            label: "Token".to_owned(),
            attribution: "Comments appear under your account.".to_owned(),
            inputs: vec![],
            steps: vec!["Paste a token.".to_owned()],
            settings_page: None,
            permissions: vec![],
            expiry_note: None,
        },
        SetupMethodDescriptor {
            kind: SetupMethodKind::VaultReference,
            label: "Vault".to_owned(),
            attribution: "Comments appear under the vault token.".to_owned(),
            inputs: vec![],
            steps: vec!["Provide secret name.".to_owned()],
            settings_page: None,
            permissions: vec![],
            expiry_note: None,
        },
    ]
}

pub(crate) fn sample_scope(host: &str) -> ExternalScope {
    ExternalScope {
        canonical_id: "acme/sudoku".to_owned(),
        display_name: "acme/sudoku".to_owned(),
        visibility: ExternalVisibility::Private,
        host: host.to_owned(),
        metadata: BTreeMap::new(),
    }
}

fn sample_item(provider_id: &str, host: &str, att_url: String, att_len: u64) -> ExternalItem {
    let now = OffsetDateTime::from_unix_timestamp(1_798_200_000).expect("ts");
    ExternalItem {
        provider_id: provider_id.to_owned(),
        host: host.to_owned(),
        external_scope: "acme/sudoku".to_owned(),
        external_id: "issue-42".to_owned(),
        external_key: "acme/sudoku#42".to_owned(),
        short_ref: "#42".to_owned(),
        url: format!("https://{host}/acme/sudoku/issues/42"),
        title: "Board flicker on resume".to_owned(),
        body_markdown: "Repro steps".to_owned(),
        normalized_state: NormalizedExternalState::Open,
        state_label: "Open".to_owned(),
        state_reason: None,
        visibility: ExternalVisibility::Private,
        author: ExternalActor {
            handle: "alice".to_owned(),
            display_name: Some("Alice".to_owned()),
            is_bot: false,
        },
        assignees: vec![],
        labels: vec!["bug".to_owned()],
        milestone: None,
        issue_type: None,
        created_at: now,
        updated_at: now,
        observed_at: now,
        counts: None,
        comments: vec![],
        timeline_refs: vec![],
        attachments: vec![ExternalAttachmentRef {
            external_attachment_id: Some("att-1".to_owned()),
            filename: "screenshot.png".to_owned(),
            media_type: Some("image/png".to_owned()),
            declared_bytes: Some(att_len),
            download_url: att_url,
            requires_provider_auth: true,
            skip_reason: None,
        }],
        regression_of_resolved: false,
        kind_hint: None,
        priority_hint: None,
        raw_payloads: BTreeMap::new(),
    }
}

pub(crate) fn build_fake_registry(
    provider_id: &str,
    host: &str,
    valid_token: &str,
    attachment_bytes: Vec<u8>,
) -> Arc<IntegrationProviderRegistry> {
    let manifest = sample_manifest(provider_id, host, HostMode::Fixed);
    let scope = sample_scope(host);
    let att_url = format!("https://files.{host}/att/screenshot.png");
    let item = sample_item(
        provider_id,
        host,
        att_url.clone(),
        attachment_bytes.len() as u64,
    );
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials.insert(
        valid_token.to_owned(),
        FakeCredentialBehavior::Valid {
            account: ValidatedAccount {
                account_display: "bot@acme".to_owned(),
                host: host.to_owned(),
                resolved_api_host: None,
                granted_scopes: vec!["issues:write".to_owned()],
                missing_permissions: vec![],
                permission_summary: "Issues read/write".to_owned(),
                expires_at: None,
            },
        },
    );
    cfg.scopes.push(scope.clone());
    cfg.items.insert(
        scope.canonical_id,
        vec![FakeItemRecord {
            item,
            is_pull_request: false,
            deleted_or_transferred: false,
        }],
    );
    cfg.attachments.insert(
        att_url,
        FakeAttachmentBehavior::Bytes {
            data: attachment_bytes,
        },
    );
    let source = Arc::new(FakeIssueSource::new(manifest, cfg));
    Arc::new(
        IntegrationProviderRegistry::builder()
            .register_source(source)
            .expect("register fake source")
            .build(),
    )
}

pub(crate) struct RunningEdge {
    pub(crate) base_url: String,
    pub(crate) server_id: Uuid,
    pub(crate) store_incarnation: Uuid,
    pub(crate) client: IntegrationEdgeClient,
    handle: Handle<SocketAddr>,
}

impl Drop for RunningEdge {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

pub(crate) struct EdgeHarnessOpts {
    pub(crate) registry: Arc<IntegrationProviderRegistry>,
    pub(crate) vault: Option<Arc<dyn VaultSecretResolver>>,
    pub(crate) app_flow_exchangers: BTreeMap<String, Arc<dyn AppFlowExchanger>>,
    pub(crate) tls: Option<(RustlsConfig, Vec<u8>)>,
}

pub(crate) async fn spawn_edge(opts: EdgeHarnessOpts) -> RunningEdge {
    let server_id = Uuid::new_v4();
    let store_incarnation = Uuid::new_v4();
    let key_ring = IntegrationKeyRing::from_single_key(1, [0x42u8; 32]).expect("key ring");
    let bridge_secret =
        BridgeSecret::from_bytes(b"bridge-secret-32-bytes-minimum-test-key!".to_vec())
            .expect("bridge secret");
    let rate_limiter = Arc::new(RateLimitScheduler::from_registry(&opts.registry));
    let egress = Arc::new(EgressHttpClient::new(EgressConfig::default()).expect("egress"));
    let fleet_ca_pem = opts.tls.as_ref().map(|(_, pem)| pem.clone());
    let service = Arc::new(
        EdgeService::new(EdgeServiceParts {
            server_id,
            store_incarnation,
            key_ring,
            bridge_secret: bridge_secret.clone(),
            registry: opts.registry,
            egress,
            rate_limiter,
            vault: opts.vault,
            app_flow_exchangers: opts.app_flow_exchangers,
            internal_ca_pem: fleet_ca_pem.clone(),
        })
        .expect("edge service"),
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind edge");
    let addr = listener.local_addr().expect("edge addr");
    let handle = Handle::<SocketAddr>::new();
    let tls_cfg = opts.tls.map(|(cfg, _)| cfg);
    let scheme = if tls_cfg.is_some() { "https" } else { "http" };
    let base_url = format!("{scheme}://127.0.0.1:{}", addr.port());
    let task_handle = handle.clone();
    tokio::spawn(async move {
        let _ = serve_edge(listener, tls_cfg, service, task_handle).await;
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    let mut client_cfg = EdgeClientConfig::new(base_url.clone(), bridge_secret);
    client_cfg.fleet_ca_pem = fleet_ca_pem;
    client_cfg.connect_timeout = Duration::from_secs(5);
    client_cfg.request_timeout = Duration::from_secs(15);
    let client = IntegrationEdgeClient::new(client_cfg).expect("edge client");
    RunningEdge {
        base_url,
        server_id,
        store_incarnation,
        client,
        handle,
    }
}
