import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import Foundation
import SwiftUI

/// Native T5 form provider for `ChecklistEditPanels` (rows 31-36, 81, 83-88, 91, 118).
/// Handles `.ticketChange` (quick panels), `.ticketForm` (Edit, Links, Archive), and `.newTicket`.
/// Never imports `WebKit`, `ChecklistSharedWeb`, or `ChecklistSharedTickets`.
@MainActor
package final class EditFormProvider: TicketFormProvider {
    private let client: ChecklistClient
    package let receipts: TicketEditReceiptStore
    private let onRefresh: () -> Void
    private let onOpenTicket: (WatchID) -> Void
    private var droppedFiles: [URL] = []

    package init(
        client: ChecklistClient,
        receipts: TicketEditReceiptStore = TicketEditReceiptStore(),
        onRefresh: @escaping () -> Void = {},
        onOpenTicket: @escaping (WatchID) -> Void = { _ in }
    ) {
        self.client = client
        self.receipts = receipts
        self.onRefresh = onRefresh
        self.onOpenTicket = onOpenTicket
    }

    package var forms: Set<TicketFormKind> { [.ticketChange, .ticketForm, .newTicket] }

    /// Only the synchronous native drop event can supply files to the form being built.
    package func withDroppedFiles(_ files: [URL], present: () -> Bool) -> Bool {
        droppedFiles = files
        defer { droppedFiles = [] }
        return present()
    }

    package func form(for intent: TicketIntent, entry: FormEntry, close: @escaping () -> Void) -> AnyView? {
        let commitEntry: CommitEntry = entry == .page ? .page : .native
        switch intent {
        case .ticketChange(let change):
            return quickPanel(for: change, intent: intent, entry: commitEntry, close: close)
        case .ticketForm(let request):
            return AnyView(TicketActionFormHost(
                client: client, request: request, entry: commitEntry,
                receipts: receipts, onRefresh: onRefresh, onOpenTicket: onOpenTicket, close: close
            ))
        case let .newTicket(project, epic):
            return openNewTicket(project: project, epic: epic, droppedFiles: droppedFiles, entry: entry, close: close)
        default:
            return nil
        }
    }

    /// Opens the native New Ticket sheet with files dropped directly onto the native list overlay (Row 35).
    /// The web page never sees a dropped path, filename, or byte.
    package func openNewTicket(
        project: TicketID,
        epic: TicketID?,
        droppedFiles: [URL],
        entry: FormEntry = .page,
        close: @escaping () -> Void
    ) -> AnyView {
        let model = NewTicketPanelModel(client: client, project: project, epic: epic, droppedFiles: droppedFiles)
        let commitEntry: CommitEntry = entry == .page ? .page : .native
        return AnyView(NewTicketPanelHost(
            model: model, entry: commitEntry, onOpenTicket: onOpenTicket, close: close
        ))
    }

    private func quickPanel(
        for change: TicketChangeIntent,
        intent: TicketIntent,
        entry: CommitEntry,
        close: @escaping () -> Void
    ) -> AnyView {
        let session = EditPanelSession(
            client: client, displayed: change.target, receipts: receipts,
            intent: intent, callbacks: (onRefresh, close)
        )
        switch change.what {
        case .status:
            return AnyView(StatusQuickPanelView(model: StatusQuickPanelModel(session: session), entry: entry))
        case .priority:
            return AnyView(PriorityQuickPanelView(model: PriorityQuickPanelModel(session: session), entry: entry))
        case .tags:
            return AnyView(TagsQuickPanelView(model: TagsQuickPanelModel(session: session), entry: entry))
        case .assignee:
            return AnyView(AssigneeQuickPanelView(model: AssigneeQuickPanelModel(session: session), entry: entry))
        case .epic:
            return AnyView(PrimaryEpicQuickPanelView(model: PrimaryEpicQuickPanelModel(session: session), entry: entry))
        }
    }
}
