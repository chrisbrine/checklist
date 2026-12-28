import Foundation

public struct IntegrationsReadRequest: Equatable, Sendable {
    public let path: [String], queryItems: [URLQueryItem], projectID: String?
    public init(path: [String], queryItems: [URLQueryItem] = [], projectID: String? = nil) {
        self.path = path; self.queryItems = queryItems; self.projectID = projectID
    }
}

public struct IntegrationsCommandRequest: Equatable, Sendable {
    public let method: String, projectID: String?, formKey: String, arguments: Data
    public init(method: String, projectID: String? = nil, formKey: String, arguments: Data) {
        self.method = method; self.projectID = projectID; self.formKey = formKey; self.arguments = arguments
    }
}

public struct IntegrationsCommandReply: Equatable, Sendable {
    public let commandID: String, outcome: String, data: Data
    public init(commandID: String, outcome: String, data: Data) {
        self.commandID = commandID; self.outcome = outcome; self.data = data
    }
}

/// Dependency-injected bridge matching `ChecklistTransport` without coupling to it in Phase 1.
/// `stageCredential` uses a dedicated non-journaled, `no-store` channel (§7.1).
public struct IntegrationsTransportBridge: Sendable {
    public let read: @Sendable (IntegrationsReadRequest) async throws -> Data
    public let stageCredential: @Sendable (Data) async throws -> Data
    public let postEphemeral: @Sendable ([String], Data) async throws -> Data
    public let command: @Sendable (IntegrationsCommandRequest) async throws -> IntegrationsCommandReply
    public let recoverCommand: @Sendable (String) async throws -> IntegrationsCommandReply?

    public init(
        read: @escaping @Sendable (IntegrationsReadRequest) async throws -> Data,
        stageCredential: @escaping @Sendable (Data) async throws -> Data,
        postEphemeral: @escaping @Sendable ([String], Data) async throws -> Data = { _, _ in
            throw IntegrationsClientError.featureUnavailable
        },
        command: @escaping @Sendable (IntegrationsCommandRequest) async throws -> IntegrationsCommandReply,
        recoverCommand: @escaping @Sendable (String) async throws -> IntegrationsCommandReply? = { _ in nil }
    ) {
        self.read = read; self.stageCredential = stageCredential; self.postEphemeral = postEphemeral
        self.command = command; self.recoverCommand = recoverCommand
    }
}

public enum IntegrationsJSONCodec {
    public static func makeDecoder() -> JSONDecoder {
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .custom { decoder in
            let container = try decoder.singleValueContainer()
            let string = try container.decode(String.self)
            if let date = parseISO8601(string) { return date }
            throw DecodingError.dataCorruptedError(in: container, debugDescription: "Invalid ISO8601 date")
        }
        return decoder
    }

    public static func makeEncoder() -> JSONEncoder {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        encoder.dateEncodingStrategy = .iso8601
        return encoder
    }

    public static func parseISO8601(_ value: String) -> Date? {
        (try? Date.ISO8601FormatStyle(includingFractionalSeconds: true).parse(value))
            ?? (try? Date.ISO8601FormatStyle().parse(value))
    }
}

/// Concrete owner-signed HTTP adapter covering all `CL-751` integration routes.
public struct IntegrationsHTTPClient: IntegrationsClientProtocol {
    private let bridge: IntegrationsTransportBridge
    public init(bridge: IntegrationsTransportBridge) { self.bridge = bridge }

    public func fetchProviders() async throws -> [IntegrationProviderManifest] {
        try decode(ProvidersEnvelope.self, from: try await bridge.read(.init(path: ["v1", "queries", "integration_providers"]))).providers
    }

    public func fetchOverview() async throws -> IntegrationsOverviewPayload {
        try decode(IntegrationsOverviewPayload.self, from: try await bridge.read(.init(path: ["v1", "queries", "integration_list"])))
    }

    public func fetchStatus(projectID: String? = nil) async throws -> IntegrationStatusSnapshot {
        let items = projectID.flatMap { $0.isEmpty ? nil : [URLQueryItem(name: "project_id", value: $0)] } ?? []
        let data = try await bridge.read(.init(path: ["v1", "queries", "integration_status"], queryItems: items, projectID: projectID))
        return try decode(IntegrationStatusSnapshot.self, from: data)
    }

    public func fetchOrganizations(_ request: ScopesListRequest) async throws -> IntegrationOrganizationsPage {
        var items = scopeParameters(request)
        items.append(.init(name: "organizations_only", value: "true"))
        let data = try await bridge.read(.init(path: ["v1", "queries", "integration_scopes_list"], queryItems: items, projectID: request.projectID))
        let page = try decode(IntegrationOrganizationsPage.self, from: data)
        guard page.connectionID == request.connectionID else { throw IntegrationsClientError.invalidResponse }
        return page
    }

    private func scopeParameters(_ request: ScopesListRequest) -> [URLQueryItem] {
        var items = [URLQueryItem(name: "connection_id", value: request.connectionID), URLQueryItem(name: "limit", value: String(max(1, request.limit)))]
        if let projectID = request.projectID, !projectID.isEmpty { items.append(.init(name: "project_id", value: projectID)) }
        if let query = request.query, !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { items.append(.init(name: "query", value: query)) }
        if let cursor = request.cursor, !cursor.isEmpty { items.append(.init(name: "cursor", value: cursor)) }
        return items
    }

    public func fetchScopes(_ request: ScopesListRequest) async throws -> IntegrationScopesPage {
        var items = scopeParameters(request)
        if let owner = request.organization { items.append(.init(name: "organization", value: owner)) }
        for remote in request.gitRemotes where !remote.isEmpty { items.append(.init(name: "git_remotes", value: remote)) }
        let data = try await bridge.read(.init(path: ["v1", "queries", "integration_scopes_list"], queryItems: items, projectID: request.projectID))
        return try decode(IntegrationScopesPage.self, from: data)
    }

    public func previewLink(_ request: LinkPreviewRequest) async throws -> IntegrationLinkPreview {
        let items = [
            URLQueryItem(name: "project_id", value: request.projectID),
            URLQueryItem(name: "connection_id", value: request.connectionID),
            URLQueryItem(name: "external_scope", value: request.externalScope),
            URLQueryItem(name: "per_run_cap", value: String(request.perRunCap)),
        ]
        let data = try await bridge.read(.init(path: ["v1", "queries", "integration_link_preview"], queryItems: items, projectID: request.projectID))
        return try decode(IntegrationLinkPreview.self, from: data)
    }

    /// Non-journaled one-use credential staging (`POST /v1/integrations/credentials/stage`).
    public func stageCredential(_ request: CredentialStageRequest) async throws -> CredentialStageResponse {
        let body = try IntegrationsJSONCodec.makeEncoder().encode(request)
        return try decode(CredentialStageResponse.self, from: try await bridge.stageCredential(body))
    }

    public func startAppFlow(_ request: AppFlowStartRequest) async throws -> AppFlowStartResponse {
        let body = try IntegrationsJSONCodec.makeEncoder().encode(request)
        return try decode(AppFlowStartResponse.self, from: try await bridge.postEphemeral(["v1", "integrations", "app-flow", "start"], body))
    }

    public func connect(_ request: ConnectAccountRequest) async throws -> ConnectAccountResponse {
        try await send("integration_connect", projectID: nil, key: "integration_connect:\(request.providerID)", payload: request)
    }
    public func editConnection(_ request: EditConnectionRequest) async throws -> ConnectAccountResponse {
        try await send("integration_connection_edit", projectID: nil, key: "integration_connection_edit:\(request.connectionID)", payload: request)
    }
    public func disconnect(_ request: DisconnectAccountRequest) async throws -> IntegrationConnection {
        (try await send("integration_disconnect", projectID: nil, key: "integration_disconnect:\(request.connectionID)", payload: request) as ConnectionEnvelope).connection
    }
    public func createLink(_ request: CreateLinkRequest) async throws -> IntegrationLink {
        (try await send("integration_link_create", projectID: request.projectID, key: "integration_link_create:\(request.projectID):\(request.externalScope)", payload: request) as LinkEnvelope).link
    }
    public func editLink(_ request: EditLinkRequest) async throws -> IntegrationLink {
        (try await send("integration_link_edit", projectID: request.projectID, key: "integration_link_edit:\(request.linkID)", payload: request) as LinkEnvelope).link
    }
    public func removeLink(_ request: RemoveLinkRequest) async throws {
        let _: EmptyEnvelope = try await send("integration_link_remove", projectID: request.projectID, key: "integration_link_remove:\(request.linkID)", payload: request)
    }
    public func resumeLinks(_ request: ResumeLinksRequest) async throws -> Int {
        (try await send("integration_links_resume", projectID: nil, key: "integration_links_resume:\(request.linkID ?? "all")", payload: request) as ResumeEnvelope).resumedCount
    }
    public func startCheck(_ request: StartCheckRequest) async throws -> IntegrationCheckStartResponse {
        try await send("integration_check_start", projectID: request.projectID, key: "integration_check_start:\(request.projectID ?? "global")", payload: request)
    }
    public func saveSettings(_ request: SaveIntegrationSettingsRequest) async throws -> SaveIntegrationSettingsResponse {
        try await send("integration_settings_save", projectID: nil, key: "integration_settings_save", payload: request)
    }

    public func fetchExternalItem(projectID: String, taskID: String, externalItemID: String, refresh: Bool) async throws -> ExternalItemDetailResponse {
        let items = [
            URLQueryItem(name: "project_id", value: projectID), URLQueryItem(name: "task_id", value: taskID),
            URLQueryItem(name: "external_item_id", value: externalItemID), URLQueryItem(name: "refresh", value: refresh ? "true" : "false"),
        ]
        return try decode(ExternalItemDetailResponse.self, from: try await bridge.read(.init(path: ["v1", "queries", "external_item_get"], queryItems: items, projectID: projectID)))
    }

    public func recoverCommandReceipt(commandID: String) async throws -> CommandRecoveryOutcome {
        guard let reply = try await bridge.recoverCommand(commandID) else { return .absent }
        return receiptOutcome(reply)
    }

    public func recoverAccount(commandID: String) async throws -> (CommandRecoveryOutcome, ConnectAccountResponse?) {
        guard let reply = try await bridge.recoverCommand(commandID) else { return (.absent, nil) }
        let outcome = receiptOutcome(reply)
        let account = outcome == .committed ? try? decode(ConnectAccountResponse.self, from: reply.data) : nil
        return (outcome, account)
    }

    private func receiptOutcome(_ reply: IntegrationsCommandReply) -> CommandRecoveryOutcome {
        if reply.outcome == "succeeded" || reply.outcome == "committed" { return .committed }
        if reply.outcome == "accepted" || reply.outcome == "unknown" { return .pending }
        return .rejected(reply.outcome)
    }

    private func send<P: Encodable, R: Decodable>(_ method: String, projectID: String?, key: String, payload: P) async throws -> R {
        let body = try IntegrationsJSONCodec.makeEncoder().encode(payload)
        let reply = try await bridge.command(.init(method: method, projectID: projectID, formKey: key, arguments: body))
        if reply.outcome == "unknown" { throw IntegrationsClientError.outcomeUnknown(commandID: reply.commandID) }
        return try decode(R.self, from: reply.data)
    }

    private func decode<T: Decodable>(_ type: T.Type, from data: Data) throws -> T {
        let decoder = IntegrationsJSONCodec.makeDecoder()
        if let wrapped = try? decoder.decode(DataEnvelope<T>.self, from: data) { return wrapped.data }
        do { return try decoder.decode(T.self, from: data) } catch { throw IntegrationsClientError.invalidResponse }
    }
}

private struct DataEnvelope<T: Decodable>: Decodable { let data: T }
private struct ProvidersEnvelope: Decodable { let providers: [IntegrationProviderManifest] }
private struct ConnectionEnvelope: Decodable { let connection: IntegrationConnection }
private struct LinkEnvelope: Decodable { let link: IntegrationLink }
private struct EmptyEnvelope: Decodable {}
private struct ResumeEnvelope: Decodable {
    let resumedCount: Int
    enum CodingKeys: String, CodingKey { case resumedCount = "resumed_count" }
    init(from decoder: any Decoder) throws { resumedCount = try decoder.container(keyedBy: CodingKeys.self).int(.resumedCount) }
}
