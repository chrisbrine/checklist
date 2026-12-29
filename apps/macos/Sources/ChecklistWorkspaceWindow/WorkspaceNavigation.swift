import ChecklistPreferences
import ChecklistSharedWeb
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package enum WorkspaceDestination: String, Codable, Equatable {
    case overview, tickets, needsYou, agents, activity
}

package enum WorkspaceSheet: Hashable, Identifiable {
    case capture, settings, newProject
    case projectSettings(WatchID)
    case projectWorkSettings(WatchID)

    package var id: Self { self }
}

package struct OwnerNoteLink: Hashable, Identifiable {
    package let ticket: WatchID
    package let message: String
    package var delivery: DeliveryAlertAddress?
    package let id = UUID()

    package init(ticket: WatchID, message: String, delivery: DeliveryAlertAddress? = nil) {
        self.ticket = ticket
        self.message = message
        self.delivery = delivery
    }
}

extension EnvironmentValues {
    @Entry package var ownerNoteLink: OwnerNoteLink? = nil
    @Entry package var workspaceRoutes = WorkspaceRoutes()
}

package struct WorkspaceRoutes: Equatable {
    package weak var state: WorkspaceWindowState?
    package let desktopEvents: DesktopEvents?
    private let openStorageAction: (@MainActor (StorageLink) -> Void)?
    private let reconnectAction: (@MainActor () -> Void)?

    package init(
        state: WorkspaceWindowState? = nil,
        desktopEvents: DesktopEvents? = nil,
        openStorage: (@MainActor (StorageLink) -> Void)? = nil,
        reconnect: (@MainActor () -> Void)? = nil
    ) {
        self.state = state
        self.desktopEvents = desktopEvents
        self.openStorageAction = openStorage
        self.reconnectAction = reconnect
    }

    package static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.state === rhs.state && lhs.desktopEvents === rhs.desktopEvents
    }

    @MainActor package func open(_ sheet: WorkspaceSheet) { state?.sheet = sheet }
    @MainActor package func open(_ link: StorageLink) { openStorageAction?(link) }
    @MainActor package func reconnect() { reconnectAction?() }
    @MainActor package func openInbox(project: String, kind: String, id: String) {
        state?.openInbox(project: project, kind: kind, id: id)
    }
    @MainActor package func openMedia(project: String, take: String, round: String?) {
        state?.openMediaReview(project: project, take: take, round: round)
    }
}

extension WorkspaceWindowState {
    package func back(on page: PageCommands) {
        if destination == .tickets && TicketLinkedDetail.handles(watcher.navigation.current?.destination) {
            watcher.back()
        } else if destination == .tickets && !reviewsMedia { page.ask(.back) }
        else { page.back() }
    }

    /// The mounted page owns the visible order, including filters and expanded Triages.
    package func ticketMove(page: PageCommands?) -> (@MainActor (Int) -> Void)? {
        guard destination == .tickets, watcher.tab == .tickets, !reviewsMedia, let page,
              !TicketLinkedDetail.handles(watcher.navigation.current?.destination) else { return nil }
        return { page.ask(.move, String($0)) }
    }
}
