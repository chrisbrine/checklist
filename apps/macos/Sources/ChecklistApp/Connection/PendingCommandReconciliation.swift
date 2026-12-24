import ChecklistTransport
import Foundation

final class PendingNotificationToken: @unchecked Sendable {
    private let token: NSObjectProtocol
    init(_ token: NSObjectProtocol) { self.token = token }
    deinit { NotificationCenter.default.removeObserver(token) }
}

extension ConnectionModel {
    func observePendingChanges() -> PendingNotificationToken {
        PendingNotificationToken(NotificationCenter.default.addObserver(forName: MediaDecisionIssue.pendingChanged, object: nil, queue: .main) { [weak self] note in
            guard let changedClient = note.object as? ChecklistClient else { return }
            Task { @MainActor [weak self] in await self?.refreshPendingCount(changedClient) }
        })
    }

    func schedulePendingReconcile(for client: ChecklistClient, changes: [ResourceInvalidation]) {
        if pendingCount > 0, !changes.isEmpty { Task { await reconcilePending(client) } }
    }

    func refreshPendingCount(_ changedClient: ChecklistClient) async {
        guard client === changedClient else { return }
        pendingCount = (try? await changedClient.pendingCommandIDs(awaitingReceiptOnly: true).count) ?? 0
    }

    func reconcilePending(_ client: ChecklistClient) async {
        guard !reconcilingPending else { return }
        reconcilingPending = true; defer { reconcilingPending = false }
        let result = await OwnerResult.reconcilePending(using: client)
        guard self.client === client else { return }
        pendingCount = result.count
        if let notice = result.notice { pendingNotice = notice }
        if result.changed { inbox?.invalidate() }
    }
}
