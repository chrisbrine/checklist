import ChecklistSharedWeb
import ChecklistTransport
import SwiftUI

@MainActor
package final class AdminPreferences {
    package let settings: PagePreference
    package let storage: PagePreference
    package let intake: PagePreference
    package let rounds: PagePreference

    package init(window: UUID?, defaults: UserDefaults) {
        func preference(_ area: AdminArea) -> PagePreference {
            PagePreference(window: window, defaults: defaults, page: "admin_" + area.rawValue)
        }
        settings = preference(.settings)
        storage = preference(.storage)
        intake = preference(.intake)
        rounds = preference(.rounds)
    }
}

@MainActor
enum AdminRegistry {
    static func page(desk: any AdminDesk, project: PageProject) -> PageRegistry {
        let registry = PageRegistry()
        registry.register(desk.area.rawValue) { _ in AdminSurface(desk: desk, project: project) }
        return registry
    }
}

/// The switch, any failure reason and the native content remain available with a broken web package.
package struct AdminPage<Native: View>: View {
    private struct Identity: Hashable {
        let client: ObjectIdentifier
        let desk: ObjectIdentifier
        let project: PageID
        let owner: PageID?
        let area: AdminArea
    }

    private let desk: any AdminDesk
    private let project: PageProject
    private let host: (ChecklistClient, DesktopEvents)
    private let preference: PagePreference
    private let native: () -> Native
    @State private var commands = PageCommands()

    package init(desk: any AdminDesk, project: PageProject, host: (ChecklistClient, DesktopEvents),
                 preference: PagePreference, @ViewBuilder native: @escaping () -> Native) {
        self.desk = desk
        self.project = project
        self.host = host
        self.preference = preference
        self.native = native
    }

    package var body: some View {
        let available = AdminSurface.canOpen(desk, project: project)
        VStack(alignment: .leading) {
            PageSwitch(preference: preference, page: desk.area.title)
                .disabled(!available)
            if let reason = preference.reason {
                Text(reason).foregroundStyle(.secondary)
            }
            if available && preference.shared {
                SharedPage(desk.area.rawValue, in: AdminRegistry.page(desk: desk, project: project),
                           projects: [project], host: host, window: (preference, commands))
                    .id(Identity(client: ObjectIdentifier(host.0), desk: ObjectIdentifier(desk),
                                 project: PageID(project.id), owner: desk.projectID.map(PageID.init), area: desk.area))
                    .focusedValue(\.sharedPage, commands)
            } else {
                native()
            }
        }
        .onChange(of: available, initial: true) {
            if !available && preference.shared { preference.shared = false }
        }
    }
}
