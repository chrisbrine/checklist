import Foundation

/// Query parameters for `GET /v1/queries/integration_link_preview` (`LinkPreviewArgs` in `checklist-api-integrations`).
public struct LinkPreviewRequest: Encodable, Equatable, Sendable {
    public var projectID: String, connectionID: String, externalScope: String, perRunCap: Int = 25
    enum CodingKeys: String, CodingKey {
        case projectID = "project_id", connectionID = "connection_id", externalScope = "external_scope", perRunCap = "per_run_cap"
    }
    public init(projectID: String, connectionID: String, externalScope: String, perRunCap: Int = 25) {
        self.projectID = projectID; self.connectionID = connectionID; self.externalScope = externalScope; self.perRunCap = perRunCap
    }
}

public struct ScopesListRequest: Equatable, Sendable {
    public var connectionID: String, projectID: String?, query: String?, cursor: String?, limit: Int, gitRemotes: [String] = []
    public var organization: String?
    public init(connectionID: String, projectID: String? = nil, query: String? = nil, cursor: String? = nil, limit: Int = 25) {
        self.connectionID = connectionID; self.projectID = projectID; self.query = query; self.cursor = cursor; self.limit = limit
    }
}

public struct AppFlowStartRequest: Encodable, Equatable, Sendable {
    public var providerID: String, organization: String?, redirectURL: String, state: String
    enum CodingKeys: String, CodingKey { case organization, state, providerID = "provider_id", redirectURL = "redirect_url" }
    public init(providerID: String, organization: String? = nil, redirectURL: String, state: String) {
        self.providerID = providerID; self.organization = organization; self.redirectURL = redirectURL; self.state = state
    }
}

/// Closed wire body for `integration_connect` (`ConnectArgs` in `commands/connect.rs`, no `inputs`).
public struct ConnectAccountRequest: Encodable, Equatable, Sendable {
    public var providerID: String, setupMethod: SetupMethodKind, host: String?
    public var credentialHandle: String?, vaultSecretName: String?, accountDisplay: String?
    enum CodingKeys: String, CodingKey {
        case host, providerID = "provider_id", setupMethod = "setup_method"
        case credentialHandle = "credential_handle", vaultSecretName = "vault_secret_name", accountDisplay = "account_display"
    }
    public init(providerID: String, setupMethod: SetupMethodKind, credentialHandle: String? = nil, vaultSecretName: String? = nil) {
        self.providerID = providerID; self.setupMethod = setupMethod; self.credentialHandle = credentialHandle; self.vaultSecretName = vaultSecretName
    }
}

public struct ConnectAccountResponse: Decodable, Equatable, Sendable {
    public var connection: IntegrationConnection, readableScopeCount: Int?, installURL: String?
    enum CodingKeys: String, CodingKey { case connection, readableScopeCount = "readable_scope_count", installURL = "install_url" }
    public init(connection: IntegrationConnection, readableScopeCount: Int? = nil, installURL: String? = nil) {
        self.connection = connection; self.readableScopeCount = readableScopeCount; self.installURL = installURL
    }
}

/// Closed wire body for `integration_connection_edit` (`EditConnectionArgs` in `commands/connection_edit.rs`, no `host`).
public struct EditConnectionRequest: Encodable, Equatable, Sendable {
    public var connectionID: String, expectedRevision: Int64, validateOnly = false
    public var credentialHandle: String?, vaultSecretName: String?, accountDisplay: String?
    enum CodingKeys: String, CodingKey {
        case connectionID = "connection_id", expectedRevision = "expected_revision", validateOnly = "validate_only"
        case credentialHandle = "credential_handle", vaultSecretName = "vault_secret_name", accountDisplay = "account_display"
    }
    public init(connectionID: String, expectedRevision: Int64, validateOnly: Bool = false) {
        self.connectionID = connectionID; self.expectedRevision = expectedRevision; self.validateOnly = validateOnly
    }
}

public struct DisconnectAccountRequest: Encodable, Equatable, Sendable {
    public var connectionID: String, expectedRevision: Int64
    enum CodingKeys: String, CodingKey { case connectionID = "connection_id", expectedRevision = "expected_revision" }
    public init(connectionID: String, expectedRevision: Int64) { self.connectionID = connectionID; self.expectedRevision = expectedRevision }
}

/// Closed wire body for `integration_link_create` (`LinkCreateArgs` in `commands/link_create.rs`).
/// `projectID` is carried in the command envelope, NEVER inside the arguments body.
public struct CreateLinkRequest: Encodable, Equatable, Sendable {
    public var projectID: String, connectionID: String, externalScope: String, scopeDisplay: String?
    public var visibility: ExternalVisibility = .unknown, epicMode: EpicMode = .createOnFirstItem, epicID: String?
    public var startMode: StartMode = .allOpen, writeBack = LinkWriteBackConfig(), activityNotesEnabled = true, perRunCap = 25
    enum CodingKeys: String, CodingKey {
        case visibility, connectionID = "connection_id", externalScope = "external_scope", scopeDisplay = "scope_display"
        case epicMode = "epic_mode", epicID = "epic_id", startMode = "start_mode"
        case writeBack = "write_back_config", activityNotesEnabled = "activity_notes_enabled", perRunCap = "per_run_cap"
    }
    public init(connectionID: String, projectID: String, externalScope: String) {
        self.connectionID = connectionID; self.projectID = projectID; self.externalScope = externalScope
    }
}

/// Closed wire body for `integration_link_edit` (`LinkEditArgs` in `commands/link_manage.rs`).
/// `projectID` is carried in the command envelope, NEVER inside the arguments body.
public struct EditLinkRequest: Encodable, Equatable, Sendable {
    public var linkID: String, projectID: String, expectedRevision: Int64
    public var epicMode: EpicMode = .createOnFirstItem, epicID: String?, startMode: StartMode?
    public var writeBack = LinkWriteBackConfig(), activityNotesEnabled = true
    enum CodingKeys: String, CodingKey {
        case linkID = "link_id", expectedRevision = "expected_revision"
        case epicMode = "epic_mode", epicID = "epic_id", startMode = "start_mode"
        case writeBack = "write_back_config", activityNotesEnabled = "activity_notes_enabled"
    }
    public init(linkID: String, projectID: String, expectedRevision: Int64) {
        self.linkID = linkID; self.projectID = projectID; self.expectedRevision = expectedRevision
    }
}

/// Closed wire body for `integration_link_remove` (`LinkRemoveArgs`, envelope `projectID` only).
public struct RemoveLinkRequest: Encodable, Equatable, Sendable {
    public var linkID: String, projectID: String, expectedRevision: Int64
    enum CodingKeys: String, CodingKey { case linkID = "link_id", expectedRevision = "expected_revision" }
    public init(linkID: String, projectID: String, expectedRevision: Int64) {
        self.linkID = linkID; self.projectID = projectID; self.expectedRevision = expectedRevision
    }
}

/// Closed wire body for `integration_links_resume` (`LinksResumeArgs` in `commands/link_manage.rs`).
public struct ResumeLinksRequest: Encodable, Equatable, Sendable {
    public var linkID: String?, confirmNoCompetingInstance = true
    enum CodingKeys: String, CodingKey { case linkID = "link_id", confirmNoCompetingInstance = "confirm_no_competing_instance" }
    public init(linkID: String? = nil, confirmNoCompetingInstance: Bool = true) {
        self.linkID = linkID; self.confirmNoCompetingInstance = confirmNoCompetingInstance
    }
}

/// Closed wire body for `integration_check_start` (`CheckStartArgs` in `commands/checks.rs`: `scope` only; `projectID` in envelope).
public struct StartCheckRequest: Encodable, Equatable, Sendable {
    public var scope: CheckRunScopeKind, projectID: String?
    enum CodingKeys: String, CodingKey { case scope }
    public init(scope: CheckRunScopeKind, projectID: String? = nil) { self.scope = scope; self.projectID = projectID }
}

public struct SaveIntegrationSettingsRequest: Encodable, Equatable, Sendable {
    public var intervalHours: Double?, expectedRevision: Int64
    enum CodingKeys: String, CodingKey { case intervalHours = "integration_check_interval_hours", expectedRevision = "expected_revision" }
    public init(intervalHours: Double?, expectedRevision: Int64) { self.intervalHours = intervalHours; self.expectedRevision = expectedRevision }

    public func encode(to encoder: Encoder) throws {
        var values = encoder.container(keyedBy: CodingKeys.self)
        // Off explicitly clears the interval.
        try values.encode(intervalHours, forKey: .intervalHours)
        try values.encode(expectedRevision, forKey: .expectedRevision)
    }
}

public enum CommandRecoveryOutcome: Equatable, Sendable { case pending, committed, absent, rejected(String?) }

/// Protocol covering all CL-751 owner-signed integration queries, staging, and commands.
public protocol IntegrationsClientProtocol: Sendable {
    func fetchProviders() async throws -> [IntegrationProviderManifest]
    func fetchOverview() async throws -> IntegrationsOverviewPayload
    func fetchStatus(projectID: String?) async throws -> IntegrationStatusSnapshot
    func fetchOrganizations(_ request: ScopesListRequest) async throws -> IntegrationOrganizationsPage
    func fetchScopes(_ request: ScopesListRequest) async throws -> IntegrationScopesPage
    func previewLink(_ request: LinkPreviewRequest) async throws -> IntegrationLinkPreview
    func stageCredential(_ request: CredentialStageRequest) async throws -> CredentialStageResponse
    func startAppFlow(_ request: AppFlowStartRequest) async throws -> AppFlowStartResponse
    func connect(_ request: ConnectAccountRequest) async throws -> ConnectAccountResponse
    func editConnection(_ request: EditConnectionRequest) async throws -> ConnectAccountResponse
    func disconnect(_ request: DisconnectAccountRequest) async throws -> IntegrationConnection
    func createLink(_ request: CreateLinkRequest) async throws -> IntegrationLink
    func editLink(_ request: EditLinkRequest) async throws -> IntegrationLink
    func removeLink(_ request: RemoveLinkRequest) async throws
    func resumeLinks(_ request: ResumeLinksRequest) async throws -> Int
    func startCheck(_ request: StartCheckRequest) async throws -> IntegrationCheckStartResponse
    func saveSettings(_ request: SaveIntegrationSettingsRequest) async throws -> SaveIntegrationSettingsResponse
    func fetchExternalItem(projectID: String, taskID: String, externalItemID: String, refresh: Bool) async throws -> ExternalItemDetailResponse
    func recoverAccount(commandID: String) async throws -> (CommandRecoveryOutcome, ConnectAccountResponse?)
    func recoverCommandReceipt(commandID: String) async throws -> CommandRecoveryOutcome
}

public extension IntegrationsClientProtocol {
    func recoverAccount(commandID: String) async throws -> (CommandRecoveryOutcome, ConnectAccountResponse?) {
        (try await recoverCommandReceipt(commandID: commandID), nil)
    }
    func fetchStatus() async throws -> IntegrationStatusSnapshot { try await fetchStatus(projectID: nil) }
    func fetchOrganizations(_ request: ScopesListRequest) async throws -> IntegrationOrganizationsPage {
        throw IntegrationsClientError.featureUnavailable
    }
}
