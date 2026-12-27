import ChecklistTicketIntents
import Foundation
import Observation
import SwiftUI

/// Destination decided natively for local files dropped onto the window above the shared web view.
/// Zero file paths, names, or bytes are ever sent to the page or `TicketIntentSink`.
package enum DropRoute: Equatable, Sendable {
    case attachToTicket(project: TicketID, task: TicketID, urls: [URL])
    case newTicket(urls: [URL])
    case ignored
}

/// Native drop coordinator sitting above the web view.
/// On an open ticket, routes dropped local files directly into native Add files (`DetailAttachFilesView`);
/// on the list (or a Triage), routes to native New Ticket. The page receives nothing.
@MainActor @Observable
package final class NoteDropCoordinator {
    package private(set) var lastRoute = DropRoute.ignored
    package private(set) var pendingTicketDrop: (project: TicketID, task: TicketID, urls: [URL])?
    package var onNewTicketDrop: ([URL]) -> Void

    package init(onNewTicketDrop: @escaping ([URL]) -> Void = { _ in }) {
        self.onNewTicketDrop = onNewTicketDrop
    }

    @discardableResult
    package func handleDrop(_ urls: [URL], selection: TicketSelectionIntent?) -> DropRoute {
        let localFiles = urls.filter(\.isFileURL)
        guard !localFiles.isEmpty else {
            lastRoute = .ignored
            return .ignored
        }
        if let selection, case .ticket(let task) = selection.target {
            pendingTicketDrop = (selection.project, task, localFiles)
            lastRoute = .attachToTicket(project: selection.project, task: task, urls: localFiles)
            return lastRoute
        }
        lastRoute = .newTicket(urls: localFiles)
        onNewTicketDrop(localFiles)
        return lastRoute
    }

    package func clearPendingTicketDrop() {
        pendingTicketDrop = nil
    }
}

/// Native SwiftUI drop target wrapper positioned above the shared web view so dropped files never reach WebKit.
package struct NativeFileDropOverlay<Content: View>: View {
    private let coordinator: NoteDropCoordinator
    private let selection: TicketSelectionIntent?
    private let content: Content

    package init(
        coordinator: NoteDropCoordinator,
        selection: TicketSelectionIntent?,
        @ViewBuilder content: () -> Content
    ) {
        self.coordinator = coordinator
        self.selection = selection
        self.content = content()
    }

    package var body: some View {
        content
            .dropDestination(for: URL.self) { urls, _ in
                coordinator.handleDrop(urls, selection: selection) != .ignored
            }
    }
}
