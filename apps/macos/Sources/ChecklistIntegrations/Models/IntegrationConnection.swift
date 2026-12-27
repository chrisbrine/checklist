import Foundation

/// Shared diagnostic and UI reason code vocabulary (`docs/external-integrations.md` §1.7).
public enum IntegrationReasonCode: Equatable, Hashable, Sendable, Codable {
    case credentialRejected, credentialExpired, permissionMissing, approvalPending
    case installationMissing, vaultUnavailable, scopeNotFound, rateLimited
    case providerUnreachable, itemDeletedOrTransferred, attachmentAccessDenied
    case attachmentTooLarge, attachmentHostDisallowed, pausedAfterRestore
    case unknown(String)

    private static let knownPairs: [(IntegrationReasonCode, String)] = [
        (.credentialRejected, "credential_rejected"), (.credentialExpired, "credential_expired"),
        (.permissionMissing, "permission_missing"), (.approvalPending, "approval_pending"),
        (.installationMissing, "installation_missing"), (.vaultUnavailable, "vault_unavailable"),
        (.scopeNotFound, "scope_not_found"), (.rateLimited, "rate_limited"),
        (.providerUnreachable, "provider_unreachable"), (.itemDeletedOrTransferred, "item_deleted_or_transferred"),
        (.attachmentAccessDenied, "attachment_access_denied"), (.attachmentTooLarge, "attachment_too_large"),
        (.attachmentHostDisallowed, "attachment_host_disallowed"), (.pausedAfterRestore, "paused_after_restore"),
    ]

    private static let toWire: [IntegrationReasonCode: String] = Dictionary(uniqueKeysWithValues: knownPairs)
    private static let fromWire: [String: IntegrationReasonCode] = Dictionary(uniqueKeysWithValues: knownPairs.map { ($0.1, $0.0) })
    private static let accountCodes: Set<IntegrationReasonCode> = [
        .credentialRejected, .credentialExpired, .permissionMissing,
        .approvalPending, .installationMissing, .vaultUnavailable,
    ]

    public var rawValue: String {
        if case .unknown(let value) = self { return value }
        return Self.toWire[self] ?? "unknown"
    }

    public var isAccountLevel: Bool { Self.accountCodes.contains(self) }
    public init(rawValue: String) { self = Self.fromWire[rawValue] ?? .unknown(rawValue) }
    public init(from decoder: any Decoder) throws { self.init(rawValue: try decoder.singleValueContainer().decode(String.self)) }
    public func encode(to encoder: any Encoder) throws { var c = encoder.singleValueContainer(); try c.encode(rawValue) }
}

public enum ConnectionState: String, Codable, Equatable, Hashable, Sendable {
    case active, needsAttention = "needs_attention", revoked
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .needsAttention
    }
}

/// Wire name `connection` (`ConnectionSummary` in `checklist-api-integrations`), rendered as **Account**.
public struct IntegrationConnection: Decodable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String, revision: Int64 = 1, providerID: String, host = "", accountDisplay: String
    public var setupMethod: SetupMethodKind?, credentialKind: String?, hasCredential = true
    public var methodLabel = "", state: ConnectionState = .active, reasonCode: IntegrationReasonCode?
    public var missingPermissions: [String] = [], permissionSummary = "", grantedScopes: [String] = []
    public var vaultSecretName: String?, installURL: String?, expiresAt: Date?, lastCheckedAt: Date?
    public var serverLinkCount: Int?, pendingActionCount = 0

    enum CodingKeys: String, CodingKey {
        case id, revision, host, state
        case providerID = "provider_id", accountDisplay = "account_display", setupMethod = "setup_method"
        case credentialKind = "credential_kind", hasCredential = "has_credential", methodLabel = "method_label"
        case reasonCode = "reason_code", missingPermissions = "missing_permissions"
        case permissionSummary = "permission_summary", grantedScopes = "granted_scopes"
        case vaultSecretName = "vault_secret_name", installURL = "install_url"
        case expiresAt = "expires_at", lastCheckedAt = "last_checked_at"
        case serverLinkCount = "link_count", pendingActionCount = "pending_action_count"
    }

    public init(id: String, providerID: String, accountDisplay: String, state: ConnectionState = .active) {
        self.id = id; self.providerID = providerID; self.accountDisplay = accountDisplay; self.state = state
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id); providerID = try c.decode(String.self, forKey: .providerID)
        revision = try c.decodeIfPresent(Int64.self, forKey: .revision) ?? 1
        host = c.str(.host); accountDisplay = c.str(.accountDisplay)
        setupMethod = try c.decodeIfPresent(SetupMethodKind.self, forKey: .setupMethod)
        credentialKind = try c.decodeIfPresent(String.self, forKey: .credentialKind)
        hasCredential = c.bool(.hasCredential, default: true); methodLabel = c.str(.methodLabel)
        state = try c.decodeIfPresent(ConnectionState.self, forKey: .state) ?? .active
        reasonCode = try c.decodeIfPresent(IntegrationReasonCode.self, forKey: .reasonCode)
        missingPermissions = try c.decodeIfPresent([String].self, forKey: .missingPermissions) ?? []
        permissionSummary = c.str(.permissionSummary)
        grantedScopes = try c.decodeIfPresent([String].self, forKey: .grantedScopes) ?? []
        vaultSecretName = try c.decodeIfPresent(String.self, forKey: .vaultSecretName)
        installURL = try c.decodeIfPresent(String.self, forKey: .installURL)
        expiresAt = try c.decodeIfPresent(Date.self, forKey: .expiresAt)
        lastCheckedAt = try c.decodeIfPresent(Date.self, forKey: .lastCheckedAt)
        serverLinkCount = try c.decodeIfPresent(Int.self, forKey: .serverLinkCount)
        pendingActionCount = c.int(.pendingActionCount)
    }
}
