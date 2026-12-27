import ChecklistEditPanels
import ChecklistGroupPanels
import ChecklistNotePanels
import ChecklistSharedTickets
import ChecklistSharedWeb
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistWatchCore
import ChecklistWorkPanels
import Foundation
import Observation

/// Navigation hooks supplied by `ChecklistApp` when hosting shared ticket pages.
@MainActor
package struct TicketPageCallbacks {
    package var openRequest: (String, String) -> Void = { _, _ in }
    package var openProject: (WatchID) -> Void = { _ in }
    package var openProjectSettings: (WatchID, Bool) -> Void = { _, _ in }
    package var openTicket: (WatchID) -> Void = { _ in }

    package init() {}
}

/// The single module boundary joining `ChecklistSharedTickets`, `TicketIntentRouter`, `WatchTicketWindow`,
/// and the four native panel providers. Hands `ChecklistClient` to the four providers alone — never to the surface.
@MainActor @Observable
package final class TicketPageHost {
    package let commands = PageCommands(hasSearch: true)
    package let windowAdapter: WatchTicketWindow
    package let router: TicketIntentRouter
    private let client: ChecklistClient

    package init(
        client: ChecklistClient,
        watcher: WatchModel,
        preference: PagePreference,
        callbacks: TicketPageCallbacks = .init(),
        defaults: UserDefaults = .standard
    ) {
        self.client = client
        let adapter = WatchTicketWindow(watcher: watcher, defaults: defaults)
        self.windowAdapter = adapter
        let providers: [any TicketFormProvider] = [
            NoteFormProvider(client: client),
            EditFormProvider(client: client),
            GroupFormProvider(client: client),
            WorkFormProvider(client: client),
        ]
        var actions = TicketRouterActions()
        actions.openRequest = { project, request in callbacks.openRequest(project.rawValue, request.rawValue) }
        actions.openProject = { project in callbacks.openProject(WatchID(project.rawValue, project.rawValue)) }
        actions.openNativeSheet = { project, sheet in
            callbacks.openProjectSettings(WatchID(project.rawValue, project.rawValue), sheet == .requirements)
        }
        actions.showNative = { preference.shared = false }
        actions.openTicketFromMenu = { project, task in callbacks.openTicket(WatchID(project.rawValue, task.rawValue)) }
        actions.savedView = { [weak adapter] intent in adapter?.applySavedView(intent) }
        self.router = TicketIntentRouter(providers: providers, actions: actions)
    }

    package func refreshScope() async {
        await windowAdapter.refreshScope(using: client)
    }

    /// Registers `TicketsSurface` with ONLY `reader`, values, `router`, and `windowAdapter` — never `client`.
    package func registry(projects: [PageProject], start: TicketsSurfaceStart) -> PageRegistry {
        let pages = PageRegistry()
        pages.register("tickets") { [projects, start, router, windowAdapter] reader in
            TicketsSurface(reader, projects: projects, start: start, sink: router, window: windowAdapter)
        }
        return pages
    }
}
