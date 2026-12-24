import ChecklistTransport
import Foundation

final class PendingNotificationToken: @unchecked Sendable {
    private let token: NSObjectProtocol
    init(_ token: NSObjectProtocol) { self.token = token }
    deinit { NotificationCenter.default.removeObserver(token) }
}

extension ConnectionModel {
    func observePendingChanges() -> PendingNotificationToken {
        PendingNotificationToken(MediaDecisionIssue.observePending { [weak self] changedClient, added in
            self?.notePendingChanged(changedClient, added: added)
        })
    }

    private func notePendingChanged(_ changedClient: ChecklistClient, added: Bool) {
        guard client === changedClient else { return }
        if added { pendingCount = max(pendingCount, 1) }
        Task { await refreshPendingCount(changedClient) }
    }

    func schedulePendingReconcile(for client: ChecklistClient, changes: [ResourceInvalidation]) {
        if pendingCount > 0, !changes.isEmpty { Task { await reconcilePending(client) } }
    }

    func refreshPendingCount(_ changedClient: ChecklistClient) async {
        guard client === changedClient else { return }
        pendingCount = (try? await changedClient.pendingCommandIDs(awaitingReceiptOnly: true).count) ?? 0
    }

    func reconcilePending(_ client: ChecklistClient) async {
        if reconcilingPending { pendingReconcileAgain = true; return }
        reconcilingPending = true; defer { reconcilingPending = false }
        repeat {
            pendingReconcileAgain = false
            let result = await OwnerResult.reconcilePending(using: client)
            guard self.client === client else { return }
            pendingCount = result.count
            if let notice = result.notice { pendingNotice = notice }
            if result.changed { inbox?.invalidate() }
        } while pendingReconcileAgain && pendingCount > 0 && self.client === client
    }
}
