import Foundation

public struct ReasonMessageContext: Sendable {
    public var providerName: String, scopeNoun: String
    public var missingPermissions: [String] = []
    public var expiresAt: Date?, retryAfterAt: Date?, timeZone: TimeZone

    public init(providerName: String, scopeNoun: String = "repository", timeZone: TimeZone = .autoupdatingCurrent) {
        self.providerName = providerName; self.scopeNoun = scopeNoun; self.timeZone = timeZone
    }
}

/// Action kind paired with a structured `IntegrationReasonCode` on the Mac (§6.2).
public enum ReasonFixAction: Equatable, Hashable, Sendable {
    case replaceToken, openSettingsPage, openSetup, checkAccess, continueSetup
    case changeSecretName, editLink, removeLink, checkNow, reconnect, none

    private static let titles: [ReasonFixAction: String] = [
        .replaceToken: "Replace token…", .openSettingsPage: "Open settings page ↗",
        .openSetup: "Open setup…", .checkAccess: "Check access",
        .continueSetup: "Continue setup", .changeSecretName: "Change secret name…",
        .editLink: "Edit…", .removeLink: "Remove link…", .checkNow: "Check now", .reconnect: "Reconnect…",
    ]

    public var buttonTitle: String? { Self.titles[self] }
}

public extension IntegrationCopy {
    static func reasonMessage(_ code: IntegrationReasonCode, context: ReasonMessageContext) -> String {
        accountReasonMessage(code, context: context) ?? linkReasonMessage(code, context: context)
    }

    private static func accountReasonMessage(_ code: IntegrationReasonCode, context: ReasonMessageContext) -> String? {
        switch code {
        case .credentialRejected: return "\(context.providerName) no longer accepts this token."
        case .credentialExpired:
            guard let expires = context.expiresAt else { return "This token expired." }
            return "This token expired on \(IntegrationDateFormat.shortDayMonth(expires, timeZone: context.timeZone))."
        case .permissionMissing:
            guard !context.missingPermissions.isEmpty else { return "This account is missing a required permission." }
            return "Missing permission: \(context.missingPermissions.joined(separator: ", "))."
        case .approvalPending: return "Waiting for your organization to approve the token."
        case .installationMissing: return "Not installed on any \(context.scopeNoun) yet."
        case .vaultUnavailable:
            return "The saved credential is unavailable in your vault. Reconnect this account or check your vault setup."
        default: return nil
        }
    }

    private static func linkReasonMessage(_ code: IntegrationReasonCode, context: ReasonMessageContext) -> String {
        switch code {
        case .scopeNotFound: return "This \(context.scopeNoun) was moved, deleted or hidden from the account."
        case .rateLimited:
            guard let retry = context.retryAfterAt else { return "\(context.providerName) asked Checklist to wait before checking again." }
            return "\(context.providerName) asked Checklist to wait. It continues at \(IntegrationDateFormat.shortTime(retry, timeZone: context.timeZone))."
        case .providerUnreachable: return "\(context.providerName) did not answer. The next check tries again."
        case .pausedAfterRestore: return "Paused after a restore."
        case .itemDeletedOrTransferred: return "This item was moved or deleted."
        default: return "This check failed. The next check tries again."
        }
    }

    static func fixAction(for connection: IntegrationConnection, canOpenDirectSettings: Bool = true) -> ReasonFixAction {
        if connection.state == .revoked { return .reconnect }
        guard connection.state == .needsAttention else { return .none }
        switch connection.reasonCode {
        case .credentialRejected, .credentialExpired:
            return credentialFix(for: connection)
        case .permissionMissing:
            if connection.credentialKind == "oauth_token" { return .reconnect }
            return canOpenDirectSettings ? .openSettingsPage : .openSetup
        case .approvalPending: return .checkAccess
        case .installationMissing: return .continueSetup
        case .vaultUnavailable: return .changeSecretName
        default: return .checkAccess
        }
    }

    private static func credentialFix(for connection: IntegrationConnection) -> ReasonFixAction {
        if connection.credentialKind == "oauth_token" || connection.setupMethod == .appFlow { return .reconnect }
        return connection.setupMethod == .vaultReference ? .changeSecretName : .replaceToken
    }

    static func fixAction(for link: IntegrationLink, accountFailed: Bool) -> ReasonFixAction {
        if accountFailed || link.state != .active { return .none }
        guard link.healthState == .needsAttention || (link.lastResult?.failedCount ?? 0) > 0 else { return .none }
        switch link.lastErrorCode ?? link.lastResult?.reasonCode {
        case .scopeNotFound: return .removeLink
        case .rateLimited: return .none
        default: return .checkNow
        }
    }

    static func suggestionReasonText(_ rawReason: String) -> String {
        switch rawReason.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "git_remote_exact": return "Matches this project’s Git remote"
        case "git_remote_repo_slug": return "Matches a Git remote repository name"
        case "workspace_slug", "sentry_slug_match": return "Matches this project’s name"
        default: return "Suggested for this project"
        }
    }

    static func supportDetailsText(
        providerName: String,
        connection: IntegrationConnection,
        timeZone: TimeZone = .autoupdatingCurrent
    ) -> String {
        var lines = ["Provider: \(providerName)", "Account: \(connection.accountDisplay)", "State: \(connection.state.rawValue)"]
        if let code = connection.reasonCode { lines.append("Reason: \(code.rawValue)") }
        if !connection.permissionSummary.isEmpty { lines.append("Permissions: \(connection.permissionSummary)") }
        if let checked = connection.lastCheckedAt { lines.append("Last check: \(IntegrationDateFormat.timestamp(checked, timeZone: timeZone))") }
        return lines.joined(separator: "\n")
    }

    static func clientErrorMessage(_ error: Error, tokenMethodLabel: String = "Token") -> String {
        guard let wire = error as? IntegrationsClientError else { return "Could not complete this request. Try again." }
        switch wire {
        case .offline: return "Checklist can’t reach the server. Try again when it reconnects."
        case .accessRefused: return "Access was refused. Reconnect in Settings."
        case .featureUnavailable: return "This server does not support integrations yet."
        case .revisionConflict: return "This record changed while you were editing. Review it and save again."
        case .outcomeUnknown: return "Checklist is not sure this change arrived."
        case .refused(_, let code, _, let details):
            return refusalMessage(code: code, details: details, tokenMethodLabel: tokenMethodLabel)
        case .invalidResponse: return "Checklist could not read the server reply. Try again."
        case .cancelled: return "Canceled."
        }
    }

    private static func refusalMessage(
        code: String?, details: IntegrationsErrorDetails, tokenMethodLabel: String
    ) -> String {
        switch code {
        case "INTEGRATION_SCOPE_ALREADY_LINKED":
            return details.existingProjectName.map { "Already linked to \($0)." } ?? "This source is already linked to another project."
        case "INTEGRATION_CHECK_INTERVAL_INVALID": return IntegrationCheckInterval.rangeError
        case "INTEGRATION_LINK_PAUSED_RESTORE": return "Links are paused after a restore. Resume them first."
        case "INTEGRATION_EDGE_UNAVAILABLE": return "The integration service did not answer. Try again shortly."
        case "INTEGRATION_CREDENTIAL_IN_MCP_ARG": return tokenInVaultWarning(tokenMethodLabel: tokenMethodLabel)
        case "INTEGRATION_CREDENTIAL_HANDLE_INVALID": return "Your token session expired. Paste the token again."
        case "INTEGRATION_PROVIDER_DISABLED": return "This provider is currently turned off on the server."
        case "INTEGRATION_ACTION_UNSUPPORTED": return "This provider does not support that option."
        default: return "Could not complete this request. Try again."
        }
    }
}
