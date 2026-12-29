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
package protocol AdminConsent: AnyObject {
    func ask(_ name: String, title: String, target: String) -> Bool
    func cancel()
}

@MainActor
enum AdminRegistry {
    static func page(desk: any AdminDesk, project: PageProject?,
                     consent: @escaping @MainActor () -> (any AdminConsent)? = { nil }) -> PageRegistry {
        let registry = PageRegistry()
        registry.register(desk.area.rawValue) { _ in
            let surface = AdminSurface(desk: desk, project: project)
            surface.consent = consent()
            return surface
        }
        return registry
    }
}

package struct AdminPage: View {
    private struct Identity: Hashable {
        let client: ObjectIdentifier
        let desk: ObjectIdentifier
        let project: PageID?
        let owner: PageID?
        let area: AdminArea
    }

    private let desk: any AdminDesk
    private let project: PageProject?
    private let host: (ChecklistClient, DesktopEvents)
    private let preference: PagePreference
    private let consent: @MainActor () -> (any AdminConsent)?
    @State private var commands = PageCommands()

    package init(desk: any AdminDesk, project: PageProject?, host: (ChecklistClient, DesktopEvents),
                 preference: PagePreference, consent: @escaping @MainActor () -> (any AdminConsent)? = { nil }) {
        self.consent = consent
        self.desk = desk
        self.project = project
        self.host = host
        self.preference = preference
    }

    package var body: some View {
        if AdminSurface.canOpen(desk, project: project) {
            SharedPage(desk.area.rawValue, in: AdminRegistry.page(desk: desk, project: project, consent: consent),
                       projects: [project].compactMap { $0 }, host: host, window: (preference, commands))
                .id(Identity(client: ObjectIdentifier(host.0), desk: ObjectIdentifier(desk),
                             project: project.map { PageID($0.id) }, owner: desk.projectID.map(PageID.init), area: desk.area))
                .focusedSceneValue(\.sharedPage, commands)
        } else {
            ContentUnavailableView("Access changed", systemImage: "lock",
                                   description: Text("Check your connection and reopen this page."))
        }
    }
}
