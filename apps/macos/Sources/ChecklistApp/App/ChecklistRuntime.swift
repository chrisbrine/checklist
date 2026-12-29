import AppKit
import ChecklistTransport
import Observation
import os
import SwiftUI
#if canImport(ChecklistPreferences)
import ChecklistPreferences
#endif

private final class BadgeReadSlot: @unchecked Sendable {
    private let lock = OSAllocatedUnfairLock<Task<Void, Never>?>(initialState: nil)

    func replace(_ next: Task<Void, Never>?) {
        let previous = lock.withLock { current -> Task<Void, Never>? in
            let old = current
            current = next
            return old
        }
        previous?.cancel()
    }

    deinit { replace(nil) }
}

@MainActor
final class ChecklistRuntime {
    let connection = ConnectionModel(windowSmoke: Bundle.main.bundleIdentifier == "org.checklist.app.remote-smoke")
    let windows = WorkspaceWindowRegistry()
    let quick = QuickCaptureController()
    let projectIcons = ProjectIconCache(directory: Bundle.main.bundleIdentifier.map {
        URL.cachesDirectory.appending(path: $0).appending(path: "ProjectIcons", directoryHint: .isDirectory)
    })
    let alertPreferences = DesktopAlertPreferences()
    private var defaultsObserver: PendingNotificationToken?
    private var humanTicketCount: Int?
    private let badgeRead = BadgeReadSlot()
    private var openPrimary: (() -> Void)?

    deinit {
        badgeRead.replace(nil)
    }

    func start(delegate: ChecklistAppDelegate, openPrimary: @escaping () -> Void) async {
        self.openPrimary = openPrimary
        delegate.quickCapture = quick
        delegate.dock = NeedsYouDock(count: { [weak self] in self?.waitingCount ?? 0 }) { [weak self] in self?.openNeedsYou() }
        guard connection.watcher == nil else { return }
        let primary = windows.primary
        connection.watcher = primary.watcher
        connection.inbox = primary.inbox
        connection.desktopAlerts = DesktopAlertDelivery(preferences: alertPreferences) { [weak self] in self?.open($0) }
        configureCapture()
        followConnection(); updateBadge()
        Task { await connection.resume() }
    }

    func reconnect() { connection.reconnect() }

    private func configureCapture() {
        quick.configure(openMain: { [weak self] in self?.openPrimary?() }) { [weak self] in
            self?.captureContent() ?? AnyView(EmptyView())
        }
    }

    private func captureContent() -> AnyView {
        AnyView(FloatingCapture(watcher: windows.primary.watcher, inputs: quick.input, editor: quick.lifecycle,
            open: { [weak self] in self?.open(.ticket(project: $0.project, id: $0.id)) },
            close: { [weak self] in self?.quick.close() }))
    }

    private func followConnection() {
        let phase = withObservationTracking { connection.streamStatus } onChange: { [weak self] in
            Task { @MainActor in self?.followConnection() }
        }
        let watcher = windows.primary.watcher
        if watcher.status != phase { watcher.connectionStatus(phase) }
        refreshBadgeTickets()
    }

    private func updateBadge() {
        defaultsObserver = PendingNotificationToken(NotificationCenter.default.addObserver(
            forName: UserDefaults.didChangeNotification, object: UserDefaults.standard, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.applyBadge() }
        })
        watchInboxCount()
        if badgeEnabled { Task { await requestBadgePermission() } }
    }

    private func watchInboxCount() {
        withObservationTracking { _ = windows.primary.inbox.count } onChange: { [weak self] in
            Task { @MainActor in self?.watchInboxCount() }
        }
        refreshBadgeTickets()
    }

    private var badgeEnabled: Bool { UserDefaults.standard.object(forKey: "showDockBadge") as? Bool ?? true }

    private var waitingCount: Int { min(100, windows.primary.inbox.count ?? 0) + min(100, humanTicketCount ?? 0) }

    /// The Dock menu. Which request it opens is the rule of `NeedsYouArrival`.
    private func openNeedsYou() {
        let state = windows.foreground ?? windows.primary
        (state.mediaProject, state.destination) = (nil, .needsYou)
        state.needsYou.arrive()
        if state === windows.primary { openPrimary?() } else { NSApp.activate(ignoringOtherApps: true) }
    }

    private func applyBadge() {
        let count = waitingCount
        NSApp?.dockTile.badgeLabel = badgeEnabled && count > 0 ? (count > 99 ? "99+" : String(count)) : nil
    }

    private func refreshBadgeTickets() {
        badgeRead.replace(nil)
        guard let client = connection.settingsClient else {
            if humanTicketCount != nil { humanTicketCount = nil }
            applyBadge()
            return
        }
        applyBadge()
        badgeRead.replace(Task { [weak self] in
            let count = try? await currentOwnerTicketCount(using: client)
            guard !Task.isCancelled, let self, connection.settingsClient === client else { return }
            if humanTicketCount != count { humanTicketCount = count }
            applyBadge()
        })
    }

    func refreshAlerts() { connection.refreshDesktopAlerts() }

    func open(_ link: StorageLink) {
        let state = windows.primary
        switch link {
        case let .ticket(project, id):
            state.noteLink = nil
            state.openTicket(.init(project, id))
        case let .note(project, id, message):
            openNote(.init(ticket: WatchID(project, id), message: message), in: state)
        case let .delivery(address):
            openNote(.init(ticket: WatchID(address.project.rawValue, address.ticket.rawValue),
                           message: address.message.rawValue, delivery: address), in: state)
        case let .request(project, id):
            state.openInbox(project: project, kind: "request", id: id)
        case let .needsYou(project, request, review):
            state.openInbox(OwnerInboxTarget(project: project, request: request, review: review))
        case let .ownerInbox(project, kind, id):
            state.openInbox(project: project, kind: kind, id: id)
        case .settingsStorage, .settingsIntegrations:
            UserDefaults.standard.set(link == .settingsStorage ? "storage" : "integrations", forKey: "settingsSection")
            state.sheet = .settings
        }
        openPrimary?()
    }
    private func openNote(_ link: OwnerNoteLink, in state: WorkspaceWindowState) {
        state.noteLink = link
        state.openTicket(link.ticket)
        state.watcher.setPanel(.history)
    }

    func refreshNoteDeliveries(_ subject: NoteSubject, _ message: String) {
        guard case let .ticket(id) = subject, let client = connection.settingsClient,
              let alertDelivery = connection.desktopAlerts else { return }
        Task { try? await alertDelivery.refreshDeliveryIssues(using: client, project: id.project, ticket: id.id, note: message) }
    }

    func checkPendingChanges() {
        guard let client = connection.settingsClient else { return }
        connection.pendingNotice = nil
        Task { await connection.reconcilePending(client) }
    }
}
