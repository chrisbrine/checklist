import ChecklistEditPanels
import ChecklistGroupPanels
import ChecklistListOptions
import ChecklistNotePanels
import ChecklistSharedTickets
import ChecklistSharedWeb
import ChecklistStyle
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistWatchCore
import ChecklistWorkPanels
import Foundation
import Observation
import SwiftUI

/// Navigation hooks supplied by `ChecklistApp` when hosting shared ticket pages.
@MainActor
package struct TicketPageCallbacks {
    package var reconnect: () -> Void = {}
    package var connectionLabel = "Waiting for this Mac to unlock."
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
    let notes: NoteFormProvider
    let edits: EditFormProvider
    private let watcher: WatchModel

    package init(
        client: ChecklistClient,
        watcher: WatchModel,
        callbacks: TicketPageCallbacks = .init(),
        defaults: UserDefaults = .standard
    ) {
        let adapter = WatchTicketWindow(watcher: watcher, defaults: defaults)
        self.watcher = watcher
        self.windowAdapter = adapter
        let refresh: @MainActor () -> Void = { [commands] in commands.ask(.refresh) }
        notes = NoteFormProvider(client: client, onDidChange: refresh)
        edits = EditFormProvider(client: client, onRefresh: refresh, onOpenTicket: callbacks.openTicket)
        let providers: [any TicketFormProvider] = [
            notes, edits,
            GroupFormProvider(client: client, onCompleted: refresh),
            WorkFormProvider(client: client, onChanged: refresh, onOpenRequirements: { callbacks.openProjectSettings($0, true) }),
        ]
        var actions = TicketRouterActions()
        actions.openRequest = { project, request in callbacks.openRequest(project.rawValue, request.rawValue) }
        actions.openProject = { project in callbacks.openProject(WatchID(project.rawValue, project.rawValue)) }
        actions.openNativeSheet = { project, sheet in
            callbacks.openProjectSettings(WatchID(project.rawValue, project.rawValue), sheet == .requirements)
        }
        actions.openTicketFromMenu = { project, task in
            let id = WatchID(project.rawValue, task.rawValue)
            guard Self.canOpen(id, watcher: watcher, client: client) else { return }
            watcher.open(.ticket(id))
        }
        actions.rowSheet = { menu, action in
            Self.rowSheet(menu, action: action, watcher: watcher, client: client, refresh: refresh)
        }
        actions.savedView = { [weak adapter] intent in adapter?.applySavedView(intent) }
        self.router = TicketIntentRouter(providers: providers, strip: notes, actions: actions)
    }

    private static func canOpen(_ id: WatchID, watcher: WatchModel, client: ChecklistClient) -> Bool {
        guard watcher.status == .current, watcher.client === client,
              watcher.selectedProject.map({ $0.project.opaqueID == id.project.opaqueID }) ?? true,
              let project = watcher.projects.value?.first(where: { $0.id.project.opaqueID == id.project.opaqueID })
        else { return false }
        return project.value["archived"].bool != true
    }

    private static func rowSheet(
        _ menu: RowMenuIntent, action: TicketRowMenuAction, watcher: WatchModel, client: ChecklistClient,
        refresh: @escaping @MainActor () -> Void
    ) -> AnyView? {
        let id = WatchID(menu.project.rawValue, menu.task.rawValue)
        guard canOpen(id, watcher: watcher, client: client) else { return nil }
        switch action {
        case .preview:
            return AnyView(TicketRowsPreview(ticket: id, key: TicketPanelText.plain(menu.key.rawValue), model: watcher))
        case .cleanup:
            return AnyView(AdministrationView(.ticketCleanup(id.id), client: client, project: id.project,
                                              sheet: true, changed: refresh))
        case .open, .copyKey: return nil
        }
    }

    func drop(_ urls: [URL]) -> Bool {
        guard !router.isPresentingControl else { return false }
        let target = windowAdapter.opened.last?.project ?? windowAdapter.query.project
        if let target, watcher.projects.value?.contains(where: {
            TicketID($0.id.project) == target && $0.value["archived"].bool == true
        }) == true { return false }
        let drops = notes.dropCoordinator
        defer { drops.clearPendingTicketDrop() }
        switch drops.handleDrop(urls, selection: notes.strip.selection) {
        case let .attachToTicket(project, task, _):
            guard windowAdapter.opened.last == OpenedRecord(project: project, id: task, kind: .ticket) else { return false }
            guard let revision = notes.strip.selection?.revision else { return false }
            return router.receive(.filesAdd(.init(project: project, id: task, revision: revision)))
        case let .newTicket(files):
            // Capture starts with the project picker unselected in All Tickets.
            let project = windowAdapter.query.project ?? TicketID("")
            return edits.withDroppedFiles(files) { router.receive(.newTicket(project: project, epic: nil)) }
        case .ignored: return false
        }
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
