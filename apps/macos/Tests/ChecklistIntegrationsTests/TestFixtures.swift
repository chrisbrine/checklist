import Foundation
@testable import ChecklistIntegrations

/// Shared test fixtures covering GitHub, Sentry, Gitea, and a synthetic 4th provider ("Example Tracker").
enum IntegrationTestFixtures {
    static let vancouverTimeZone = TimeZone(identifier: "America/Vancouver") ?? TimeZone(secondsFromGMT: -28_800)!

    static func fixedDate(year: Int = 2026, month: Int = 12, day: Int = 26, hour: Int = 16, minute: Int = 10) -> Date {
        var comps = DateComponents()
        comps.calendar = Calendar(identifier: .gregorian)
        comps.timeZone = TimeZone(secondsFromGMT: 0)
        comps.year = year; comps.month = month; comps.day = day; comps.hour = hour; comps.minute = minute
        return comps.date!
    }

    static func githubManifest() -> IntegrationProviderManifest {
        var m = IntegrationProviderManifest(
            id: "github", displayName: "GitHub", summary: "Issues from repositories", category: .codeHost
        )
        m.host = ProviderHostConfig(mode: .fixed, defaultHost: "api.github.com")
        m.hostAllowlistTemplates = ["api.github.com", "github.com"]
        m.capabilities.close = true; m.capabilities.closeNotPlanned = true
        m.capabilities.reopen = true; m.capabilities.visibility = true

        var app = SetupMethodSpec(kind: .appFlow, label: "GitHub App", attribution: "Comments appear as the Checklist app.")
        app.inputs = [SetupInputField(id: "organization", label: "Organization", required: false)]
        app.steps = ["Start GitHub App setup.", "Install on repositories."]
        app.settingsPage = SettingsPageTemplate(label: "Create GitHub App", urlTemplate: "https://github.com/settings/apps/new")
        app.permissions = [ProviderPermission(name: "Issues", level: "Read and write", reason: "Read and close issues.")]

        var token = SetupMethodSpec(kind: .token, label: "Token", attribution: "Comments appear under your own account.")
        token.steps = ["Open GitHub token page.", "Paste the token here."]
        token.settingsPage = SettingsPageTemplate(
            label: "Open GitHub token page",
            urlTemplate: "https://github.com/settings/personal-access-tokens/new?name=Checklist&issues=write"
        )
        token.permissions = app.permissions

        var vault = SetupMethodSpec(kind: .vaultReference, label: "Vault", attribution: "Comments appear as the secret owner.")
        vault.steps = ["Store token in Fleet secrets.", "Enter only the secret name."]

        m.credentialKinds = ["github_app_installation", "fine_grained_pat", "oauth_token", "vault_reference"]
        m.setupMethods = [app, token, vault]
        m.actions = [
            ProviderActionSpec(id: "close_on_done", label: "Close issue on Done", help: "Closes with a comment.", defaultEnabled: true),
            ProviderActionSpec(id: "comment_on_cancel", label: "Comment on cancel", help: "Posts a note.", defaultEnabled: true),
            ProviderActionSpec(id: "close_on_cancel", label: "Close as not planned", help: "Closes issue.", defaultEnabled: false),
        ]
        m.stateLabels = ["open": "Open", "closed": "Closed"]
        return m
    }

    static func sentryManifest() -> IntegrationProviderManifest {
        var m = IntegrationProviderManifest(
            id: "sentry", displayName: "Sentry", summary: "Errors from Sentry projects", category: .errorMonitor
        )
        m.itemNoun = DisplayNoun(singular: "error", plural: "errors")
        m.scopeNoun = DisplayNoun(singular: "project", plural: "projects")
        m.scopePlaceholder = "org/project"
        m.host = ProviderHostConfig(mode: .fixed, defaultHost: "sentry.io")
        m.hostAllowlistTemplates = ["sentry.io", "*.sentry.io"]
        m.capabilities.resolve = true; m.capabilities.unresolve = true; m.capabilities.counts = true

        var token = SetupMethodSpec(kind: .token, label: "Token", attribution: "Comments appear under the integration's name.")
        token.inputs = [SetupInputField(id: "org", label: "Organization slug", required: true)]
        token.steps = ["Create an internal integration.", "Paste the token here."]
        token.settingsPage = SettingsPageTemplate(
            label: "Create Sentry integration",
            urlTemplate: "https://sentry.io/settings/{org}/developer-settings/new-internal/"
        )
        token.permissions = [ProviderPermission(name: "Issue & Event", level: "Read & Write", reason: "Read and resolve errors.")]

        var vault = SetupMethodSpec(kind: .vaultReference, label: "Vault", attribution: "Comments appear under the integration's name.")
        vault.steps = ["Enter the Fleet secret name."]

        m.credentialKinds = ["internal_integration_token", "oauth_token", "vault_reference"]
        m.setupMethods = [token, vault]
        m.actions = [
            ProviderActionSpec(id: "resolve_on_done", label: "Resolve error on Done", help: "Resolves error.", defaultEnabled: true),
            ProviderActionSpec(id: "close_on_done", label: "Unsupported close", help: "Hidden by capabilities.", defaultEnabled: false),
        ]
        m.stateLabels = ["open": "Unresolved", "closed": "Resolved"]
        return m
    }

    static func giteaManifest() -> IntegrationProviderManifest {
        var m = IntegrationProviderManifest(
            id: "gitea", displayName: "Gitea", summary: "Issues from Gitea repositories", category: .codeHost
        )
        m.host = ProviderHostConfig(mode: .configurable, defaultHost: nil)
        m.hostAllowlistTemplates = ["{host}"]
        m.capabilities.close = true; m.capabilities.reopen = true; m.capabilities.visibility = true

        var token = SetupMethodSpec(kind: .token, label: "Token", attribution: "Comments appear as the token user.")
        token.inputs = [SetupInputField(id: "host", label: "Gitea host", kind: .host, required: true)]
        token.steps = ["Open Gitea token settings.", "Paste the token here."]
        token.settingsPage = SettingsPageTemplate(
            label: "Open Gitea token settings",
            urlTemplate: "https://{host}/user/settings/applications"
        )
        m.credentialKinds = ["bot_token"]
        m.setupMethods = [token]
        return m
    }

    /// Synthetic 4th provider proving zero hardcoded provider screens or branches (§7).
    static func syntheticFourthProviderManifest() -> IntegrationProviderManifest {
        var m = IntegrationProviderManifest(
            id: "example_tracker", displayName: "Example Tracker", summary: "Work items from Example Tracker", category: .issueTracker
        )
        m.itemNoun = DisplayNoun(singular: "report", plural: "reports")
        m.scopeNoun = DisplayNoun(singular: "board", plural: "boards")
        m.scopePlaceholder = "team/board"
        m.host = ProviderHostConfig(mode: .fixed, defaultHost: "tracker.example.test")
        m.hostAllowlistTemplates = ["tracker.example.test"]
        m.capabilities.close = true; m.capabilities.comment = true

        var token = SetupMethodSpec(kind: .token, label: "API Key", attribution: "Comments appear as Example Bot.")
        token.steps = ["Generate an API key on Example Tracker.", "Paste it here."]
        token.settingsPage = SettingsPageTemplate(
            label: "Open Example Tracker keys",
            urlTemplate: "https://tracker.example.test/settings/keys"
        )
        token.permissions = [ProviderPermission(name: "Reports", level: "Read and write", reason: "Sync reports.")]

        var vault = SetupMethodSpec(kind: .vaultReference, label: "Vault", attribution: "Comments appear as Example Bot.")
        vault.steps = ["Enter the secret name."]
        m.setupMethods = [token, vault]
        m.credentialKinds = ["bot_token", "vault_reference"]
        m.actions = [
            ProviderActionSpec(id: "close_on_done", label: "Close report on Done", help: "Closes report.", defaultEnabled: true),
        ]
        return m
    }
}

/// Thread-safe fake `IntegrationsClientProtocol` recording every call for unit & view-model tests.
final class FakeIntegrationsClient: IntegrationsClientProtocol, @unchecked Sendable {
    private let lock = NSLock()
    var providersResult: Result<[IntegrationProviderManifest], Error> = .success([
        IntegrationTestFixtures.githubManifest(),
        IntegrationTestFixtures.sentryManifest(),
        IntegrationTestFixtures.giteaManifest(),
    ])
    var overviewResult: Result<IntegrationsOverviewPayload, Error> = .success(.init())
    var statusResult: Result<IntegrationStatusSnapshot, Error> = .success(.init())
    var scopesPage = IntegrationScopesPage()
    var organizationsHandler: (@Sendable (ScopesListRequest) async throws -> IntegrationOrganizationsPage)?
    var scopesHandler: (@Sendable (ScopesListRequest) async throws -> IntegrationScopesPage)?
    var stageResult: Result<CredentialStageResponse, Error> = .success(.init(credentialHandle: "handle-one-use-1"))
    var appFlowStartResult: Result<AppFlowStartResponse, Error> = .success(
        .init(manifestURL: "https://github.com/settings/apps/new", manifestJSON: "{\"name\":\"Checklist\"}", appName: "Checklist")
    )
    var statusHandler: (@Sendable (String?) async throws -> IntegrationStatusSnapshot)?
    var connectHandler: (@Sendable (ConnectAccountRequest) async throws -> ConnectAccountResponse)?
    var editConnectionHandler: (@Sendable (EditConnectionRequest) async throws -> ConnectAccountResponse)?
    var previewHandler: (@Sendable (LinkPreviewRequest) async throws -> IntegrationLinkPreview)?
    var createLinkHandler: (@Sendable (CreateLinkRequest) async throws -> IntegrationLink)?
    var editLinkHandler: (@Sendable (EditLinkRequest) async throws -> IntegrationLink)?
    var saveSettingsHandler: (@Sendable (SaveIntegrationSettingsRequest) async throws -> SaveIntegrationSettingsResponse)?
    var startCheckHandler: (@Sendable (StartCheckRequest) async throws -> IntegrationCheckStartResponse)?
    var recoveryOutcome: CommandRecoveryOutcome = .absent

    private(set) var stagedRequests: [CredentialStageRequest] = []
    private(set) var connectRequests: [ConnectAccountRequest] = []
    private(set) var startedChecks: [StartCheckRequest] = []
    private(set) var resumedRequests: [ResumeLinksRequest] = []
    private(set) var disconnectedRequests: [DisconnectAccountRequest] = []
    private(set) var removedLinks: [RemoveLinkRequest] = []

    func fetchProviders() async throws -> [IntegrationProviderManifest] { try lock.withLock { providersResult }.get() }
    func fetchOverview() async throws -> IntegrationsOverviewPayload { try lock.withLock { overviewResult }.get() }
    func fetchStatus(projectID: String?) async throws -> IntegrationStatusSnapshot {
        if let handler = lock.withLock({ statusHandler }) { return try await handler(projectID) }
        return try lock.withLock { statusResult }.get()
    }

    func offerOwners(_ owners: String..., provider: String = "github") {
        organizationsHandler = { request in
            .init(connectionID: request.connectionID, providerID: provider,
                  organizations: owners.map { .init(id: $0, displayName: $0) })
        }
    }

    func fetchOrganizations(_ request: ScopesListRequest) async throws -> IntegrationOrganizationsPage {
        guard let handler = lock.withLock({ organizationsHandler }) else { throw IntegrationsClientError.featureUnavailable }
        return try await handler(request)
    }

    func fetchScopes(_ request: ScopesListRequest) async throws -> IntegrationScopesPage {
        if let handler = lock.withLock({ scopesHandler }) { return try await handler(request) }
        return lock.withLock { scopesPage }
    }

    func previewLink(_ request: LinkPreviewRequest) async throws -> IntegrationLinkPreview {
        if let handler = lock.withLock({ previewHandler }) { return try await handler(request) }
        return IntegrationLinkPreview(matchingCount: 42, isLowerBound: false, alreadyImported: 3, perRunCap: 25)
    }

    func stageCredential(_ request: CredentialStageRequest) async throws -> CredentialStageResponse {
        lock.withLock { stagedRequests.append(request) }
        return try lock.withLock { stageResult }.get()
    }

    func startAppFlow(_ request: AppFlowStartRequest) async throws -> AppFlowStartResponse {
        try lock.withLock { appFlowStartResult }.get()
    }

    func connect(_ request: ConnectAccountRequest) async throws -> ConnectAccountResponse {
        lock.withLock { connectRequests.append(request) }
        if let handler = lock.withLock({ connectHandler }) { return try await handler(request) }
        return ConnectAccountResponse(connection: IntegrationConnection(id: "conn-1", providerID: request.providerID, accountDisplay: "acme-bot"), readableScopeCount: 12)
    }

    func editConnection(_ request: EditConnectionRequest) async throws -> ConnectAccountResponse {
        if let handler = lock.withLock({ editConnectionHandler }) { return try await handler(request) }
        return ConnectAccountResponse(connection: IntegrationConnection(id: request.connectionID, providerID: "github", accountDisplay: "acme-bot"), readableScopeCount: 8)
    }

    func disconnect(_ request: DisconnectAccountRequest) async throws -> IntegrationConnection {
        lock.withLock { disconnectedRequests.append(request) }
        return IntegrationConnection(id: request.connectionID, providerID: "github", accountDisplay: "acme-bot", state: .revoked)
    }

    func createLink(_ request: CreateLinkRequest) async throws -> IntegrationLink {
        if let handler = lock.withLock({ createLinkHandler }) { return try await handler(request) }
        return IntegrationLink(id: "link-new", connectionID: request.connectionID, projectID: request.projectID, providerID: "github", scope: request.externalScope)
    }

    func editLink(_ request: EditLinkRequest) async throws -> IntegrationLink {
        if let handler = lock.withLock({ editLinkHandler }) { return try await handler(request) }
        return IntegrationLink(id: request.linkID, connectionID: "conn-1", projectID: request.projectID, providerID: "github", scope: "acme/sudoku")
    }

    func removeLink(_ request: RemoveLinkRequest) async throws { lock.withLock { removedLinks.append(request) } }
    func resumeLinks(_ request: ResumeLinksRequest) async throws -> Int { lock.withLock { resumedRequests.append(request) }; return 2 }

    func startCheck(_ request: StartCheckRequest) async throws -> IntegrationCheckStartResponse {
        lock.withLock { startedChecks.append(request) }
        if let handler = lock.withLock({ startCheckHandler }) { return try await handler(request) }
        return IntegrationCheckStartResponse(operationID: "op-1", runID: "run-1", joined: false)
    }

    func saveSettings(_ request: SaveIntegrationSettingsRequest) async throws -> SaveIntegrationSettingsResponse {
        if let handler = lock.withLock({ saveSettingsHandler }) { return try await handler(request) }
        let nextRev = request.expectedRevision + 1
        lock.withLock {
            if case .success(var current) = statusResult {
                current.intervalHours = request.intervalHours
                current.settingsRevision = nextRev
                statusResult = .success(current)
            }
        }
        return SaveIntegrationSettingsResponse(intervalHours: request.intervalHours, settingsRevision: nextRev)
    }

    func fetchExternalItem(projectID: String, taskID: String, externalItemID: String, refresh: Bool) async throws -> ExternalItemDetailResponse {
        ExternalItemDetailResponse(item: ExternalItemRef(providerID: "github", providerName: "GitHub", category: .codeHost, externalKey: "acme/sudoku#123", url: "https://github.com/acme/sudoku/issues/123"))
    }

    func recoverCommandReceipt(commandID: String) async throws -> CommandRecoveryOutcome { lock.withLock { recoveryOutcome } }
}

final class FakeLoopbackReceiver: OAuthLoopbackControlling, @unchecked Sendable {
    let state = "fixed-test-state-123"
    var callbackResult: Result<LoopbackOAuthCallback, Error> = .success(.init(code: "manifest-code-xyz", state: "fixed-test-state-123"))
    private(set) var cancelled = false

    func start(manifestActionURL: URL?, manifestJSON: String?) async throws -> LoopbackOAuthSessionInfo {
        LoopbackOAuthSessionInfo(
            launchURL: URL(string: "http://127.0.0.1:41234/start/abc")!,
            callbackURL: URL(string: "http://127.0.0.1:41234/cb/def")!,
            state: state
        )
    }
    func updateManifestPage(actionURL: URL, manifestJSON: String) throws {}
    func waitForCallback() async throws -> LoopbackOAuthCallback { try callbackResult.get() }
    func cancel() { cancelled = true }
}
