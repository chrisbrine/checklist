import ChecklistIntegrations
import ChecklistOwner
import ChecklistTransport
import Foundation

/// Bridges `ChecklistClient` to `IntegrationsTransportBridge` (reads, signed commands, non-journaled setup POSTs).
enum IntegrationsClientAdapter {
    static func makeClient(client: ChecklistClient, namespace: UUID) -> IntegrationsHTTPClient {
        let scopeTag = namespace.uuidString
        let bridge = IntegrationsTransportBridge(
            read: { req in
                try await mapErrors {
                    try await client.read(.init(
                        req.path, arguments: req.queryItems, projectID: req.projectID,
                        scopeGeneration: scopeTag, reusable: false
                    )).body
                }
            },
            stageCredential: { body in
                try await mapErrors {
                    try await client.sendEphemeralOwnerPost(
                        method: "integration_credential_stage",
                        path: ["v1", "integrations", "credentials", "stage"], body: body
                    )
                }
            },
            postEphemeral: { path, body in
                try await mapErrors {
                    try await client.sendEphemeralOwnerPost(method: ephemeralMethod(for: path), path: path, body: body)
                }
            },
            command: { req in
                try await sendCommand(req, using: client)
            },
            recoverCommand: { commandID in
                try await recoverReceipt(commandID, using: client)
            }
        )
        return IntegrationsHTTPClient(bridge: bridge)
    }

    private static func ephemeralMethod(for path: [String]) -> String {
        if path == ["v1", "integrations", "app-flow", "start"] { return "integration_app_flow_start" }
        return path.last ?? "integration_ephemeral"
    }

    private static func sendCommand(
        _ req: IntegrationsCommandRequest, using client: ChecklistClient
    ) async throws -> IntegrationsCommandReply {
        try await mapErrors {
            let args = try injectProjectID(req.projectID, into: req.arguments)
            let intent = OwnerIntent(
                method: req.method, target: .init(projectID: req.projectID, form: req.formKey),
                arguments: args, bodyFields: .init(projectID: req.projectID != nil)
            )
            let receipt = try await client.sendOwnerCommand(intent, verifyTarget: {})
            if ["failed", "rejected"].contains(receipt.outcome) {
                throw parseReceiptError(receipt.body, statusCode: receipt.statusCode)
            }
            return IntegrationsCommandReply(commandID: receipt.id, outcome: receipt.outcome, data: receipt.body)
        }
    }

    private static func recoverReceipt(
        _ commandID: String, using client: ChecklistClient
    ) async throws -> IntegrationsCommandReply? {
        do {
            guard let receipt = try await client.recoverCommand(commandID, retiringAbsence: true) else { return nil }
            return IntegrationsCommandReply(commandID: receipt.id, outcome: receipt.outcome, data: receipt.body)
        } catch ClientError.invalidRequest {
            return try await recoverRetainedReceipt(commandID, using: client)
        } catch ClientError.outcomeUnknown {
            return IntegrationsCommandReply(commandID: commandID, outcome: "accepted", data: Data())
        } catch {
            throw convertError(error)
        }
    }

    private static func recoverRetainedReceipt(
        _ commandID: String, using client: ChecklistClient
    ) async throws -> IntegrationsCommandReply? {
        do {
            let scope = try await client.currentScope()
            let projection = try await client.read(.init(["v1", "commands", commandID], reusable: false))
            guard try await client.currentScope() == scope else { throw IntegrationsClientError.offline }
            let envelope = (try? JSONDecoder().decode(WatchValue.self, from: projection.body)) ?? .null
            guard let outcome = envelope["command_outcome"].string else { throw IntegrationsClientError.invalidResponse }
            return IntegrationsCommandReply(commandID: commandID, outcome: outcome, data: projection.body)
        } catch ClientError.refused(404, "NOT_FOUND"), ClientError.refused(404, nil) {
            return nil
        } catch {
            throw convertError(error)
        }
    }

    private static func injectProjectID(_ projectID: String?, into body: Data) throws -> Data {
        guard let projectID else { return body }
        guard var obj = try JSONSerialization.jsonObject(with: body) as? [String: Any] else {
            throw ClientError.invalidRequest
        }
        obj["project_id"] = projectID
        return try JSONSerialization.data(withJSONObject: obj)
    }

    private static func parseReceiptError(_ body: Data, statusCode: Int) -> IntegrationsClientError {
        let envelope = (try? JSONDecoder().decode(WatchValue.self, from: body)) ?? .null
        let err = envelope["error"]
        let code = err["code"].string
        let message = err["message"].string
        let details = parseErrorDetails(err["details"])
        if code == "REVISION_CONFLICT" { return .revisionConflict }
        let status: Int = (400...599).contains(statusCode) ? statusCode : fallbackStatus(for: code)
        return .refused(status: status, code: code, message: message, details: details)
    }

    private static func fallbackStatus(for code: String?) -> Int {
        switch code {
        case "INTEGRATION_CREDENTIAL_VALIDATION_FAILED": 422
        case "INTEGRATION_EDGE_UNAVAILABLE": 503
        case "FORBIDDEN", "HUMAN_CHANNEL_REQUIRED", "SCOPE_DENIED", "INTEGRATION_OWNER_OR_ORCHESTRATOR_REQUIRED": 403
        case "INVALID_REQUEST", "VALIDATION_FAILED", "INTEGRATION_CREDENTIAL_HANDLE_INVALID",
             "INTEGRATION_CREDENTIAL_HANDLE_EXPIRED", "INTEGRATION_HOST_INVALID": 400
        default: 409
        }
    }

    private static func parseErrorDetails(_ raw: WatchValue) -> IntegrationsErrorDetails {
        let reason = raw["reason_code"].string.map(IntegrationReasonCode.init(rawValue:))
        let missing = raw["missing_permissions"].array.compactMap(\.string)
        let project = raw["existing_project_name"].string
        let retryAt = raw["retry_after_at"].string.flatMap(IntegrationsJSONCodec.parseISO8601)
            ?? raw["retry_after_seconds"].integer.map { Date().addingTimeInterval(TimeInterval($0)) }
        return IntegrationsErrorDetails(
            reasonCode: reason, missingPermissions: missing, existingProjectName: project, retryAfterAt: retryAt
        )
    }

    private static func mapErrors<T>(_ work: () async throws -> T) async throws -> T {
        do { return try await work() } catch { throw convertError(error) }
    }

    private static func convertError(_ error: Error) -> IntegrationsClientError {
        if let wire = error as? IntegrationsClientError { return wire }
        if error is CancellationError { return .cancelled }
        guard let clientError = error as? ClientError else { return .invalidResponse }
        switch clientError {
        case .outcomeUnknown(let id): return .outcomeUnknown(commandID: id)
        case .revoked, .pairingRequired, .ownerProofRefused: return .accessRefused
        case .refused(let status, let code) where status == 401 || status == 403:
            return .refused(status: status, code: code, message: nil, details: .init())
        case .refused(404, nil), .refused(404, "NOT_FOUND"), .refused(501, _):
            return .featureUnavailable
        case .refused(412, _), .refused(_, "REVISION_CONFLICT"):
            return .revisionConflict
        case .refused(let status, let code):
            return .refused(status: status, code: code, message: nil, details: .init())
        case .offline, .stale, .reset, .trust, .transferInterrupted:
            return .offline
        default:
            return .invalidResponse
        }
    }
}

/// Loads Epics lazily for a single project (chosen in `LinkProjectSheet` or a linked project missing an Epic name).
enum IntegrationsProjectEpicLoader {
    static func loadEpics(
        client: ChecklistClient, projectID: String, namespace: UUID
    ) async -> [IntegrationEpicSummary] {
        let query = ProjectionQuery(
            ["v1", "projects", projectID, "epics"],
            arguments: [
                .init(name: "projection", value: "summary"),
                .init(name: "include_archived", value: "false"),
                .init(name: "limit", value: "100"),
            ],
            projectID: projectID, scopeGeneration: namespace.uuidString, reusable: false
        )
        guard let value = try? await client.read(query).decode(WatchValue.self) else { return [] }
        return value["groups"].array.compactMap { row in
            guard let id = row["id"].string, !id.isEmpty else { return nil }
            let name = row.text("name", "title", "key") ?? id
            return IntegrationEpicSummary(id: id, name: name)
        }
    }
}

/// Resolves sanitized Git remotes only from a cryptographically verified local workspace binding.
enum IntegrationsWorkspaceRemotesLoader {
    static func loadRemotes(
        client: ChecklistClient, projectID: String, namespace: UUID, searchRoots: [URL]? = nil
    ) async -> [String] {
        let query = ProjectionQuery(
            ["v1", "projects", projectID, "settings"],
            projectID: projectID, scopeGeneration: namespace.uuidString, reusable: false
        )
        guard let value = try? await client.read(query).decode(WatchValue.self) else { return [] }
        let binding = value["workspace_binding"]
        guard let rootRef = binding["root_ref"].string,
              let rootFingerprint = binding["root_fingerprint"].string else { return [] }
        return await Task.detached(priority: .utility) {
            IntegrationGitConfig.readVerifiedWorkspaceRemotes(
                rootRef: rootRef, rootFingerprint: rootFingerprint, searchRoots: searchRoots
            )
        }.value
    }
}
