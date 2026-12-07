#if canImport(ChecklistPreferences)
import ChecklistPreferences
#endif
import ChecklistTransport

extension ConnectionModel {
    var settingsStatus: SettingsContext.Connection {
        SettingsContext.Connection(client: settingsClient, identity: identity, status: status)
    }

    func refreshDesktopAlerts(
        using client: ChecklistClient? = nil, changes: [ResourceInvalidation] = [], scope: InstallationScope? = nil
    ) {
        alertRefresh?.cancel()
        guard let client = client ?? settingsClient, let desktopAlerts else { return }
        if let scope { desktopAlerts.recordDeliveryEvents(changes, scope: scope) }
        for change in changes where change.kind == "grant_revoked" || change.kind == "scope_revoked" {
            if let project = change.projectID { desktopAlerts.revoke(project: project) }
        }
        let projects = (watcher?.projects.value ?? []).compactMap { row in
            row.value["alert_override"].string.map { (row.id.project.opaqueID, $0) }
        }
        desktopAlerts.setProjectDefaults(Dictionary(projects, uniquingKeysWith: { _, latest in latest }))
        alertRefresh = Task { [weak desktopAlerts] in
            do { try await desktopAlerts?.reconcile(using: client) }
            catch ClientError.revoked { desktopAlerts?.clear() }
            catch {}
        }
    }

    func clearDesktopAlerts() {
        alertRefresh?.cancel()
        alertRefresh = nil
        desktopAlerts?.clear()
    }
}
