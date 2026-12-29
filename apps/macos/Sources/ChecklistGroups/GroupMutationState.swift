import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation

package enum GroupOperationError: Error {
    case directionCursorsUnavailable
    case tooManyMembers

    package static func message(_ error: Error) -> String {
        if let issue = error as? Self { return issue.description }
        if case ClientError.refused(_, let code?) = error, let refusal = refusals[code] { return refusal }
        if case ClientError.stale = error { return stale }
        if case ClientError.journalFull = error { return "The local draft journal has no room for another draft." }
        return WatchIssue(error).title
    }

    private var description: String {
        switch self {
        case .directionCursorsUnavailable: "Completing all members needs a direction check for each ticket."
        case .tooManyMembers: "The server can change up to 1,000 members in one Triage status operation."
        }
    }

    private static let stale = "This record changed. Open it again to review the current version."

    private static let refusals = [
        "CAPACITY_EXCEEDED": Self.tooManyMembers.description,
        "TRIAGE_TRANSITION_BLOCKED": "The server blocked at least one ticket. The Triage status stayed the same.",
        "EPIC_IN_USE": "Move or archive the Epic’s current tickets before archiving it.",
        "EPIC_REQUIRED": "Choose a replacement Epic for this ticket.",
        "INVALID_TRANSITION": "The selected change is unavailable for the current status.",
        "ACTUAL_SESSION_REQUIRED": "The orchestrating conversation must perform this action.",
        "PROJECT_ARCHIVED": "Restore the project before making this change.",
        "REVISION_CONFLICT": stale,
    ]
}

@MainActor @Observable
package final class GroupMutationState {
    private(set) var isReady = false
    private(set) var running = false
    private(set) var issue: String?
    private(set) var pendingID: String?

    @ObservationIgnored private var installation: InstallationScope?
    @ObservationIgnored private var pending: GroupCommand?

    package let gateway: GroupGateway
    package let draftScope: DraftScope

    package init(using gateway: GroupGateway, feature: String) {
        self.gateway = gateway
        draftScope = DraftScope(projectID: gateway.project, form: "group:" + Data(feature.utf8).ownerDigest)
    }

    package var canSubmit: Bool { isReady && !running && pendingID == nil }

    package func restore() async {
        guard !isReady, !running else { return }
        running = true
        defer { running = false }
        do {
            let current = try await gateway.client.currentScope()
            guard installation == nil || installation == current else { throw ClientError.stale }
            installation = current
            try await loadPending()
            issue = nil
            isReady = true
        } catch {
            report(error)
        }
    }

    func loadDraft() async throws -> GroupTextDraft? {
        _ = try await requireSameInstallation()
        guard let data = try await gateway.client.draft(for: draftScope) else { return nil }
        return try JSONDecoder().decode(GroupTextDraft.self, from: data)
    }

    func saveDraft(_ draft: GroupTextDraft) async throws {
        _ = try await requireSameInstallation()
        let data = try JSONEncoder().encode(draft)
        try await gateway.client.saveDraft(data, target: draftScope)
    }

    package func submit(_ build: () throws -> GroupCommand, draft: GroupTextDraft? = nil) async -> WatchID? {
        guard canSubmit else { return nil }
        return await perform {
            let scope = try await requireSameInstallation()
            let command = try build()
            if let draft { try await saveDraft(draft) }
            let action = try command.action(using: gateway)
            let data = try JSONEncoder().encode(command)
            let feature = CommandFeature(scope: draftScope, content: data)
            let result = try await action.send(using: gateway.client, scope: scope, feature: feature)
            return try await settle(result, command: command, clearDraft: draft != nil)
        }
    }

    package func recover(retry: Bool, clearDraft: Bool = false) async -> WatchID? {
        guard isReady, let pendingID, let pending else { return nil }
        return await perform {
            let scope = try await requireSameInstallation()
            let result: OwnerResult
            if retry {
                let action = try pending.action(using: gateway)
                result = try await action.retry(pendingID, using: gateway.client, scope: scope, feature: draftScope)
            } else {
                result = try await OwnerResult.recoverFeature(pendingID, target: draftScope, using: gateway.client)
            }
            return try await settle(result, command: pending, clearDraft: clearDraft)
        }
    }

    package func report(_ error: Error) { issue = GroupOperationError.message(error) }

    private func perform(_ run: () async throws -> WatchID?) async -> WatchID? {
        guard !running else { return nil }
        running = true
        issue = nil
        defer { running = false }
        do { return try await run() }
        catch {
            report(error)
            do { try await loadPending() }
            catch { isReady = false }
            return nil
        }
    }

    private func loadPending() async throws {
        _ = try await requireSameInstallation()
        guard let command = try await gateway.client.featureCommand(for: draftScope) else {
            pending = nil
            pendingID = nil
            return
        }
        guard let content = command.content else { throw ClientError.invalidResponse }
        pending = try JSONDecoder().decode(GroupCommand.self, from: content)
        pendingID = command.id
    }

    private func requireSameInstallation() async throws -> InstallationScope {
        guard let installation, try await gateway.client.currentScope() == installation else {
            throw ClientError.stale
        }
        return installation
    }

    private func settle(_ result: OwnerResult, command: GroupCommand, clearDraft: Bool) async throws -> WatchID? {
        _ = try await requireSameInstallation()
        switch result {
        case .pending(let commandID):
            pending = command
            pendingID = commandID
            return nil
        case .committed(let commandID, let data):
            let group = try command.committedGroup(data, project: gateway.project)
            try await gateway.client.retireFeature(draftScope, commandID: commandID, removeDraft: clearDraft)
            pending = nil
            pendingID = nil
            return group.id
        }
    }
}
