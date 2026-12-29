import ChecklistPreferences
import ChecklistTransport
import ChecklistWatchCore

extension ConnectionModel {
    package var settingsStatus: SettingsContext.Connection {
        SettingsContext.Connection(client: settingsClient, identity: identity, status: status)
    }

    package func refreshDesktopAlerts(
        using client: ChecklistClient? = nil, changes: [ResourceInvalidation] = [],
        scope: InstallationScope? = nil, isBootstrap: Bool = false
    ) {
        guard let client = client ?? settingsClient, let desktopAlerts else {
            alertRefresh?.cancel(); alertRefresh = nil
            return
        }
        applyDesktopAlertChanges(changes, scope: scope, to: desktopAlerts)
        guard desktopAlerts.isEnabled else {
            alertRefresh?.cancel(); alertRefresh = nil
            desktopAlerts.clearIfNeeded()
            return
        }
        desktopAlerts.markDirty(changes: changes, isBootstrap: isBootstrap)
        syncAlertProjectDefaults(to: desktopAlerts)
        guard isBootstrap || changes.isEmpty || desktopAlerts.hasDirtyAlerts || changes.contains(where: { $0.delivery != nil }) else { return }
        scheduleDesktopAlertReconcile(using: client, alerts: desktopAlerts)
    }

    private func applyDesktopAlertChanges(
        _ changes: [ResourceInvalidation], scope: InstallationScope?, to desktopAlerts: DesktopAlertDelivery
    ) {
        if let scope { desktopAlerts.recordDeliveryEvents(changes, scope: scope) }
        for change in changes where change.kind == "grant_revoked" || change.kind == "scope_revoked" {
            if let project = change.projectID { desktopAlerts.revoke(project: project) }
        }
    }

    private func syncAlertProjectDefaults(to desktopAlerts: DesktopAlertDelivery) {
        let projects = (watcher?.projects.value ?? []).compactMap { row in
            row.value["alert_override"].string.map { (row.id.project.opaqueID, $0) }
        }
        desktopAlerts.setProjectDefaults(Dictionary(projects, uniquingKeysWith: { _, latest in latest }))
    }

    private func scheduleDesktopAlertReconcile(using client: ChecklistClient, alerts desktopAlerts: DesktopAlertDelivery) {
        alertRefresh?.cancel()
        alertRefresh = Task { [weak desktopAlerts] in
            do { try await desktopAlerts?.reconcileDirty(using: client) }
            catch ClientError.revoked { desktopAlerts?.clear() }
            catch {}
        }
    }

    package func clearDesktopAlerts() {
        alertRefresh?.cancel()
        alertRefresh = nil
        desktopAlerts?.clear()
    }
}
