import ChecklistTransport
import Foundation

package struct MediaDecisionRound: Hashable, Sendable {
    package let project: OpaqueID
    package let roundID: OpaqueID

    package init(project: String, roundID: String) {
        self.project = project.opaqueID
        self.roundID = roundID.opaqueID
    }
}

package enum MediaDecisionIssue: Error, Equatable {
    case neverArrived
    case roundDeleted
    case receiptExpired

    package var message: String {
        switch self {
        case .neverArrived: "Your last decision never reached the server, and the round has changed since. Look again before you decide."
        case .roundDeleted: "The round was deleted. The server does not have your last decision."
        case .receiptExpired: "The server received your last decision, but its receipt has expired."
        }
    }

    package static let methods: Set<String> = ["media_decide", "media_adopt_suggestion"]
    package static let pendingChanged = Notification.Name("ChecklistPendingCommandsChanged")
    package static let pendingAddedKey = "added"

    /// What the owner reads while the outcome of a decision is open.
    package static let waiting = "It is not certain yet whether the server has this decision. Until it is, no other one can be sent."

    private struct RoundEntry {
        weak var client: ChecklistClient?
        let round: MediaDecisionRound
        var issues: [MediaDecisionIssue]
    }

    @MainActor private static var endedByID: [OpaqueID: Self] = [:]
    @MainActor private static var endedOrder: [OpaqueID] = []
    @MainActor private static var roundEntries: [RoundEntry] = []

    @MainActor package static func ended(for id: String) -> Self? { endedByID[id.opaqueID] }

    @MainActor package static func finish(
        _ issue: Self, id: String, round: MediaDecisionRound? = nil, client: ChecklistClient
    ) -> Self {
        let key = id.opaqueID
        if let existing = endedByID[key] {
            if let round, existing != .neverArrived { record(existing, for: round, client: client) }
            return existing
        }
        endedOrder.append(key)
        endedByID[key] = issue
        while endedOrder.count > 64 { endedByID.removeValue(forKey: endedOrder.removeFirst()) }
        if let round, issue != .neverArrived { record(issue, for: round, client: client) }
        notifyPendingChanged(client)
        return issue
    }

    @MainActor private static func record(_ issue: Self, for round: MediaDecisionRound, client: ChecklistClient) {
        roundEntries.removeAll { $0.client == nil }
        if let index = roundEntries.firstIndex(where: { $0.client === client && $0.round == round }) {
            if !roundEntries[index].issues.contains(issue) { roundEntries[index].issues.append(issue) }
            return
        }
        roundEntries.append(.init(client: client, round: round, issues: [issue]))
        while roundEntries.count > 64 { roundEntries.removeFirst() }
    }

    @MainActor package static func roundNotice(project: String, roundID: String, client: ChecklistClient) -> String? {
        roundEntries.removeAll { $0.client == nil }
        let target = MediaDecisionRound(project: project, roundID: roundID)
        guard let list = roundEntries.first(where: { $0.client === client && $0.round == target })?.issues,
              !list.isEmpty else { return nil }
        return list.map(\.message).joined(separator: " ")
    }

    @MainActor package static func clearExpiredRoundNotice(project: String, roundID: String, client: ChecklistClient) {
        roundEntries.removeAll { $0.client == nil }
        let target = MediaDecisionRound(project: project, roundID: roundID)
        guard let index = roundEntries.firstIndex(where: { $0.client === client && $0.round == target }) else { return }
        roundEntries[index].issues.removeAll { $0 == .receiptExpired }
        if roundEntries[index].issues.isEmpty { roundEntries.remove(at: index) }
    }

    @MainActor package static func notifyPendingChanged(_ client: ChecklistClient, added: Bool = false) {
        NotificationCenter.default.post(name: pendingChanged, object: client, userInfo: added ? [pendingAddedKey: true] : nil)
    }

    package static func observePending(_ onChanged: @escaping @MainActor (ChecklistClient, Bool) -> Void) -> NSObjectProtocol {
        NotificationCenter.default.addObserver(forName: pendingChanged, object: nil, queue: nil) { note in
            guard let client = note.object as? ChecklistClient else { return }
            let added = (note.userInfo?[pendingAddedKey] as? Bool) == true
            if Thread.isMainThread { MainActor.assumeIsolated { onChanged(client, added) } }
            else { Task { @MainActor in onChanged(client, added) } }
        }
    }

    package static func shouldCheckReceipt(after error: any Error) -> Bool {
        switch error {
        case WatchIssue.changed, ClientError.stale, ClientError.refused(404, _), ClientError.refused(409, _), ClientError.refused(412, _):
            return true
        default:
            return false
        }
    }

    package static func stopsPendingPass(_ error: any Error) -> Bool {
        switch error {
        case is CancellationError, ClientError.offline, ClientError.pairingRequired, ClientError.revoked,
             ClientError.identityChanged, ClientError.trust, ClientError.refused(401, _), ClientError.refused(500...599, _):
            return true
        default:
            return false
        }
    }
}
