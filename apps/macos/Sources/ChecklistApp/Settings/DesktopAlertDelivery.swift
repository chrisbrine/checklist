import ChecklistTransport
import Foundation
import UserNotifications

@MainActor
public final class DesktopAlertDelivery: NSObject, UNUserNotificationCenterDelegate {
    public let preferences: DesktopAlertPreferences
    private let center: UNUserNotificationCenter
    private let open: (StorageLink) -> Void
    private var installation: String?
    private var preferencesInstallation: String?
    private var planner = DesktopAlertPlanner()
    private var routes: [String: AlertNotificationRoute] = [:]
    private var latest: [DesktopAlertSignal] = []
    private var opening: AlertNotificationRoute?
    private var generation = UUID()
    private var restoredInstallation: String?
    private var deliveryScope: InstallationScope?
    private var issues = DesktopDeliveryLedger()
    let alertNamespace = UUID()
    var alertTracker = DesktopAlertDirtyTracker()

    public init(preferences: DesktopAlertPreferences, open: @escaping (StorageLink) -> Void) {
        self.preferences = preferences
        self.open = open
        center = .current()
        super.init()
        center.delegate = self
    }

    public func update(_ signals: [DesktopAlertSignal], installation: String, preferencesInstallation: String) async {
        let newScope = self.installation != installation
        if newScope { clearPresentation(); self.installation = installation }
        self.preferencesInstallation = preferencesInstallation
        latest = signals
        let snapshot = UUID()
        generation = snapshot
        let status = await center.notificationSettings().authorizationStatus
        guard current(snapshot) else { return }
        let allowed = status == .authorized || status == .provisional
        if restoredInstallation != installation { await restoreDelivered(generation: snapshot, authorized: allowed) }
        guard current(snapshot) else { return }
        let plan = planner.update(signals, preferences: preferences, installation: preferencesInstallation, authorized: allowed)
        remove(plan.remove.map {
            AlertNotificationRoute.identifier(project: $0.project, id: $0.id, kind: $0.kind, installation: installation)
        })
        routePendingClick()
        for signal in plan.send {
            guard current(snapshot) else { return }
            await deliver(signal, installation: installation, generation: snapshot)
        }
    }

    package func setProjectDefaults(_ values: [OpaqueID: String]) {
        preferences.updateProjectDefaults(values)
    }

    public func preferencesChanged() async {
        if let installation, let preferencesInstallation {
            await update(latest, installation: installation, preferencesInstallation: preferencesInstallation)
        }
    }

    public func clear() {
        clearPresentation()
        deliveryScope = nil
        issues = DesktopDeliveryLedger()
        alertTracker.reset()
    }

    package var isEnabled: Bool { preferences.enabled }
    package var hasDirtyAlerts: Bool { alertTracker.hasDirty }

    package func markDirty(changes: [ResourceInvalidation], isBootstrap: Bool) {
        alertTracker.markDirty(changes: changes, isBootstrap: isBootstrap)
    }

    package func clearIfNeeded() {
        guard installation != nil || !routes.isEmpty || !latest.isEmpty || deliveryScope != nil ||
                alertTracker.hasState else { return }
        clear()
    }

    private func clearPresentation() {
        generation = UUID()
        remove(Array(routes.keys))
        installation = nil
        preferencesInstallation = nil
        latest = []
        restoredInstallation = nil
        planner = DesktopAlertPlanner()
    }

    func assigned(for installation: String) -> [DesktopAlertSignal] {
        self.installation == installation ? latest.filter { $0.kind != .deliveryIssue } : []
    }

    package func recordDeliveryEvents(_ events: [ResourceInvalidation], scope: InstallationScope) {
        guard preferences.enabled, events.contains(where: { $0.delivery != nil }) else { return }
        selectDeliveryScope(scope)
        issues.apply(events)
        if let installation, installation == scope.alertKey {
            let retained = Set(issues.signals.map { AlertNotificationRoute(installation: installation, signal: $0).identifier })
            remove(routes.compactMap { $0.value.kind == .deliveryIssue && !retained.contains($0.key) ? $0.key : nil })
        }
    }

    private func selectDeliveryScope(_ scope: InstallationScope) {
        if deliveryScope != scope { issues = DesktopDeliveryLedger(); deliveryScope = scope }
    }

    func deliveryIssues(in scope: InstallationScope) -> [DesktopAlertSignal] {
        selectDeliveryScope(scope)
        return issues.signals
    }

    func needsLegacyDeliveryRead(in scope: InstallationScope) -> Bool {
        selectDeliveryScope(scope)
        return !issues.hasExactEvents
    }

    func replaceLegacyIssues(for note: StorageLink, with fresh: [DesktopAlertSignal], scope: InstallationScope) {
        selectDeliveryScope(scope)
        issues.replace(note, legacy: fresh)
    }

    public func revoke(project: String) {
        generation = UUID()
        issues.revoke(project: project.opaqueID)
        latest.removeAll { $0.project == project }
        alertTracker.revoke(project: project)
        remove(routes.compactMap { $0.value.project == project ? $0.key : nil })
        if opening?.project == project { opening = nil }
    }

    private func current(_ snapshot: UUID) -> Bool { generation == snapshot && !Task.isCancelled }

    private func restoreDelivered(generation: UUID, authorized: Bool) async {
        let delivered = await center.deliveredNotifications()
        guard current(generation), let installation, let preferencesInstallation else { return }
        let eligible = authorized ? latest.filter { preferences.allows($0, installation: preferencesInstallation) } : []
        let records = Dictionary(eligible.map {
            (AlertNotificationRoute(installation: installation, signal: $0).identifier, $0)
        }, uniquingKeysWith: { _, latest in latest })
        for notification in delivered where notification.request.identifier.hasPrefix("checklist.") {
            let id = notification.request.identifier
            let payload = notification.request.content.userInfo["route"] as? Data
            if let signal = records[id], let route = AlertNotificationRoute.decode(payload, identifier: id),
               route.clicked(installation: installation, eligible: [signal]) != nil {
                routes[id] = route
                planner.didSend(signal)
            } else {
                remove([id])
            }
        }
        restoredInstallation = installation
    }

    private func deliver(_ signal: DesktopAlertSignal, installation: String, generation: UUID) async {
        let route = AlertNotificationRoute(installation: installation, signal: signal)
        guard let payload = try? JSONEncoder().encode(route) else { return }
        let content = UNMutableNotificationContent()
        content.title = signal.kind == .needsYou ? "Checklist · Needs You" : "Checklist · Delivery needs attention"
        content.body = signal.kind == .needsYou ? "Open the item in Checklist." : "Open Checklist for the delivery receipt."
        content.userInfo = ["route": payload]
        let id = route.identifier
        routes[id] = route
        do {
            try await center.add(.init(identifier: id, content: content, trigger: nil))
            if current(generation) {
                planner.didSend(signal)
            } else if routes[id] == nil {
                remove([id])
            }
        } catch { if routes[id] == route { routes[id] = nil } }
    }

    private func remove(_ identifiers: [String]) {
        guard !identifiers.isEmpty else { return }
        center.removePendingNotificationRequests(withIdentifiers: identifiers)
        center.removeDeliveredNotifications(withIdentifiers: identifiers)
        for id in identifiers { routes[id] = nil }
    }

    private func routePendingClick() {
        guard let route = opening, let installation, let preferencesInstallation else { return }
        opening = nil
        let deliveries = deliveryScope?.alertKey == installation ? issues.signals : []
        let eligible = (assigned(for: installation) + deliveries).filter {
            preferences.allows($0, installation: preferencesInstallation)
        }
        guard let target = route.clicked(installation: installation, eligible: eligible) else { return }
        remove([route.identifier])
        open(target)
    }

    nonisolated public func userNotificationCenter(_ center: UNUserNotificationCenter,
                                                    didReceive response: UNNotificationResponse) async {
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier else { return }
        let request = response.notification.request
        guard let route = AlertNotificationRoute.decode(request.content.userInfo["route"] as? Data,
                                                        identifier: request.identifier) else { return }
        await MainActor.run {
            opening = route
            routePendingClick()
        }
    }

    nonisolated public func userNotificationCenter(_ center: UNUserNotificationCenter,
                                                    willPresent notification: UNNotification) async -> UNNotificationPresentationOptions {
        [.banner, .list]
    }
}

extension AlertNotificationRoute {
    /// Where a click leads. The request can be snoozed, answered or canceled by now, and it opens all the same: the page
    /// reads it with the rights of this moment. Everything else still has to be current.
    func clicked(installation: String, eligible: [DesktopAlertSignal]) -> StorageLink? {
        guard self.installation == installation else { return nil }
        if let current = authorizedTarget(installation: installation, eligible: eligible) { return current }
        switch target {
        case .needsYou: return target
        case .request, .ownerInbox(_, "review", _):
            // An older release wrote this link. The record of now knows its request, else the list has to do.
            return eligible.first { $0.id.opaqueID == id.opaqueID && $0.kind == kind && $0.project.opaqueID == project.opaqueID }?.target ?? target
        default: return nil
        }
    }
}
