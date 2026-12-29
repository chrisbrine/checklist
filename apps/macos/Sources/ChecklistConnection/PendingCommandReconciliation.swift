import AppKit
import ChecklistOwner
import ChecklistTransport
import Foundation

package final class PendingNotificationToken: @unchecked Sendable {
    private let token: NSObjectProtocol
    package init(_ token: NSObjectProtocol) { self.token = token }
    deinit { NotificationCenter.default.removeObserver(token) }
}

package final class ConnectionWakeObserver: @unchecked Sendable {
    private let registrations: [(NotificationCenter, NSObjectProtocol)]
    package init(centers: [(NotificationCenter, Notification.Name)] = ConnectionWakeObserver.defaultNotifications,
                 onWake: @escaping @MainActor @Sendable () -> Void) {
        registrations = centers.map { center, name in
            (center, center.addObserver(forName: name, object: nil, queue: .main) { _ in MainActor.assumeIsolated { onWake() } })
        }
    }
    deinit { for (center, token) in registrations { center.removeObserver(token) } }
    package static var defaultNotifications: [(NotificationCenter, Notification.Name)] {
        [(DistributedNotificationCenter.default(), .init("com.apple.screenIsUnlocked")),
         (NSWorkspace.shared.notificationCenter, NSWorkspace.screensDidWakeNotification),
         (NSWorkspace.shared.notificationCenter, NSWorkspace.didWakeNotification),
         (NotificationCenter.default, NSApplication.didBecomeActiveNotification)]
    }
}

extension ConnectionModel {
    package var canStartAutomaticRetry: Bool { !busy && !retryingAutomatically && credentialsEnabled && watchTask == nil }
    package func stopAutomaticRetries() {
        retryOrigin = nil; retryTask?.cancel(); retryTask = nil
        automaticRetryTask?.cancel(); automaticRetryTask = nil
        retryingAutomatically = false; connectGeneration &+= 1
    }
    package func handleWake() {
        guard credentialsEnabled else { return }
        if watchTask != nil, let client { Task { await client.wakeReconnect() } }
        else if let target = retryOrigin, canStartAutomaticRetry, !canReplace, streamStatus != .revoked {
            automaticRetryTask = Task { await connectAutomatic(target) }
        }
    }
    package func reconnect() {
        guard credentialsEnabled else { return }
        if watchTask != nil, let client { Task { await client.wakeReconnect() } }
        else if let target = retryOrigin { Task { await connect(to: target) } }
        else { Task { await connect() } }
    }
    package func connectAutomatic(_ origin: ServerOrigin) async {
        guard canStartAutomaticRetry else { return }
        let generation = connectGeneration
        retryingAutomatically = true; retryOrigin = nil; retryTask?.cancel(); retryTask = nil
        defer { finishAutomaticConnect(generation: generation) }
        do {
            guard let selected = await selectClient(for: origin), connectGeneration == generation else { return }
            try await finishProbe(selected, origin: origin, initial: false, generation: generation)
        } catch is CancellationError {}
        catch { if connectGeneration == generation { noteConnectFailure(error, origin: origin) } }
    }
    private func finishAutomaticConnect(generation: UInt64) {
        guard connectGeneration == generation else { return }
        retryingAutomatically = false; automaticRetryTask = nil
        if watchTask == nil { startupPending = false }
    }
    func observePendingChanges() -> PendingNotificationToken {
        PendingNotificationToken(MediaDecisionIssue.observePending { [weak self] changedClient, added in
            self?.notePendingChanged(changedClient, added: added)
        })
    }
    private func notePendingChanged(_ changedClient: ChecklistClient, added: Bool) {
        guard client === changedClient else { return }
        if added && pendingCount < 1 { pendingCount = 1 }
        Task { await refreshPendingCount(changedClient) }
    }
    package func schedulePendingReconcile(for client: ChecklistClient, changes: [ResourceInvalidation]) {
        if pendingCount > 0, !changes.isEmpty { Task { await reconcilePending(client) } }
    }
    package func refreshPendingCount(_ changedClient: ChecklistClient) async {
        guard client === changedClient else { return }
        let next = (try? await changedClient.pendingCommandIDs(awaitingReceiptOnly: true).count) ?? 0
        if pendingCount != next { pendingCount = next }
    }
    package func reconcilePending(_ client: ChecklistClient) async {
        if reconcilingPending { pendingReconcileAgain = true; return }
        reconcilingPending = true; defer { reconcilingPending = false }
        repeat {
            pendingReconcileAgain = false
            let result = await OwnerResult.reconcilePending(using: client)
            guard self.client === client else { return }
            if pendingCount != result.count { pendingCount = result.count }
            if let notice = result.notice, pendingNotice != notice { pendingNotice = notice }
            if result.changed { inbox?.invalidate() }
        } while pendingReconcileAgain && pendingCount > 0 && self.client === client
    }
}
