import Foundation

public enum CredentialStageMethod: String, Codable, Equatable, Hashable, Sendable {
    case token, appFlowCode = "app_flow_code", oauthStart = "oauth_start", oauthPoll = "oauth_poll"
}

/// Non-journaled, redacted request for `POST /v1/integrations/credentials/stage` (§7.1).
public struct CredentialStageRequest: Encodable, Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible {
    public var providerID: String, methodKind: CredentialStageMethod, secretPayload: String, host: String?, connectionID: String?
    enum CodingKeys: String, CodingKey {
        case providerID = "provider_id", methodKind = "method_kind", secretPayload = "secret_payload", host
        case connectionID = "connection_id"
    }
    public init(
        providerID: String, methodKind: CredentialStageMethod, secretPayload: String,
        host: String? = nil, connectionID: String? = nil
    ) {
        self.providerID = providerID; self.methodKind = methodKind; self.secretPayload = secretPayload
        self.host = host; self.connectionID = connectionID
    }
    public var description: String {
        "CredentialStageRequest(providerID: \(providerID), methodKind: \(methodKind.rawValue), secretPayload: [REDACTED])"
    }
    public var debugDescription: String { description }
}

struct DeviceAuthorizationReply: Decodable, Hashable, Sendable, CustomStringConvertible, CustomDebugStringConvertible {
    let status: String, pollHandle: String?, userCode: String?, interval: Int?
    enum CodingKeys: String, CodingKey {
        case status, interval, pollHandle = "poll_handle", userCode = "user_code"
    }
    var description: String { "DeviceAuthorizationReply([REDACTED])" }
    var debugDescription: String { description }
}

public struct CredentialStageResponse: Decodable, Equatable, Hashable, Sendable, CustomStringConvertible, CustomDebugStringConvertible {
    public var credentialHandle: String, expiresAt: Date?
    var oauth: DeviceAuthorizationReply?
    var editableClientID: Bool?
    enum CodingKeys: String, CodingKey {
        case credentialHandle = "credential_handle", expiresAt = "expires_at", oauth
        case editableClientID = "editable_client_id"
    }
    public init(credentialHandle: String, expiresAt: Date? = nil) {
        self.credentialHandle = credentialHandle; self.expiresAt = expiresAt
    }
    public var description: String { "CredentialStageResponse(credentialHandle: [REDACTED])" }
    public var debugDescription: String { description }
}

public struct AppFlowStartResponse: Codable, Equatable, Hashable, Sendable {
    public var manifestURL: String, manifestJSON: String, appName: String
    public var state: String?, installURL: String?, expiresAt: Date?
    enum CodingKeys: String, CodingKey {
        case state, manifestURL = "manifest_url", manifestJSON = "manifest_json"
        case appName = "app_name", installURL = "install_url", expiresAt = "expires_at"
    }
    public init(manifestURL: String, manifestJSON: String, appName: String, state: String? = nil) {
        self.manifestURL = manifestURL; self.manifestJSON = manifestJSON; self.appName = appName; self.state = state
    }
}

/// Detects accidental paste of raw tokens or private keys into non-secret fields (§2.3, §7.1).
public enum SecretShapeDetector {
    private static let prefixes = ["ghp_", "github_pat_", "gho_", "ghs_", "ghu_", "ghr_", "sntrys_", "sntryu_", "bearer "]

    public static func looksLikeSecret(_ value: String) -> Bool {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        let lowered = trimmed.lowercased()
        if prefixes.contains(where: { lowered.hasPrefix($0) }) { return true }
        if trimmed.contains("-----BEGIN ") && trimmed.contains("PRIVATE KEY-----") { return true }
        return lowered.count >= 40 && lowered.unicodeScalars.allSatisfy {
            (48...57).contains($0.value) || (97...102).contains($0.value)
        }
    }
}

public struct IntegrationsErrorDetails: Equatable, Sendable {
    public var reasonCode: IntegrationReasonCode?
    public var missingPermissions: [String]
    public var existingProjectName: String?
    public var retryAfterAt: Date?

    public init(
        reasonCode: IntegrationReasonCode? = nil,
        missingPermissions: [String] = [],
        existingProjectName: String? = nil,
        retryAfterAt: Date? = nil
    ) {
        self.reasonCode = reasonCode; self.missingPermissions = missingPermissions
        self.existingProjectName = existingProjectName; self.retryAfterAt = retryAfterAt
    }
}

/// Structured error returned by the integrations transport layer (never includes raw secrets).
public enum IntegrationsClientError: Error, Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible {
    case offline, accessRefused, featureUnavailable, revisionConflict, invalidResponse, cancelled
    case outcomeUnknown(commandID: String)
    case refused(status: Int, code: String?, message: String?, details: IntegrationsErrorDetails)

    public var isAccessRefused: Bool {
        if case .accessRefused = self { return true }
        if case .refused(let status, _, _, _) = self { return status == 401 || status == 403 }
        return false
    }

    public var isFeatureUnavailable: Bool {
        if case .featureUnavailable = self { return true }
        if case .refused(let status, let code, _, _) = self {
            return status == 404 && (code == nil || code == "NOT_FOUND" || code == "ROUTE_NOT_FOUND")
        }
        return false
    }

    public var isRevisionConflict: Bool {
        if case .revisionConflict = self { return true }
        if case .refused(let status, let code, _, _) = self { return status == 412 || code == "REVISION_CONFLICT" }
        return false
    }

    public var uncertainCommandID: String? {
        if case .outcomeUnknown(let id) = self { return id }; return nil
    }

    public var refusalDetails: IntegrationsErrorDetails? {
        if case .refused(_, _, _, let details) = self { return details }; return nil
    }

    public var refusalCode: String? {
        if case .refused(_, let code, _, _) = self { return code }; return nil
    }

    public var description: String {
        switch self {
        case .offline: "IntegrationsClientError.offline"
        case .accessRefused: "IntegrationsClientError.accessRefused"
        case .featureUnavailable: "IntegrationsClientError.featureUnavailable"
        case .revisionConflict: "IntegrationsClientError.revisionConflict"
        case .outcomeUnknown: "IntegrationsClientError.outcomeUnknown"
        case .refused(let status, let code, _, _): "IntegrationsClientError.refused(\(status), \(code ?? "none"))"
        case .invalidResponse: "IntegrationsClientError.invalidResponse"
        case .cancelled: "IntegrationsClientError.cancelled"
        }
    }
    public var debugDescription: String { description }
}
