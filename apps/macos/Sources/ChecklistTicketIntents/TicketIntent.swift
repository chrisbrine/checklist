import Foundation

/// Closed list of every intent kind the Tickets surface can emit.
/// Hostile-page tests iterate over `allCases` so any new kind is covered automatically.
package enum TicketIntentKind: String, CaseIterable, Hashable, Sendable {
    case ticketSelection = "ticket_selection"
    case deselect
    case ticketChange = "ticket_change"
    case ticketForm = "ticket_form"
    case newTicket = "new_ticket"
    case note
    case noteCorrect = "note_correct"
    case filesAdd = "files_add"
    case fileManage = "file_manage"
    case fileLookup = "file_lookup"
    case sourceLookup = "source_lookup"
    case handOut = "hand_out"
    case rowMenu = "row_menu"
    case copyText = "copy_text"
    case groupForm = "group_form"
    case bulkForm = "bulk_form"
    case workForm = "work_form"
    case reviewForm = "review_form"
    case handoffForm = "handoff_form"
    case openRequest = "open_request"
    case openProject = "open_project"
    case nativeSheet = "native_sheet"
    case nativePage = "native_page"
    case view
    case savedView = "saved_view"
}

/// Closed value union crossing from `ChecklistSharedTickets` into native panels.
/// Carries displayed IDs, revisions, handles, filters, and view names only — never commands or signed arguments.
package enum TicketIntent: Equatable, Sendable {
    case ticketSelection(TicketSelectionIntent)
    case deselect
    case ticketChange(TicketChangeIntent)
    case ticketForm(TicketFormIntent)
    case newTicket(project: TicketID, epic: TicketID?)
    case note(project: TicketID, target: TicketSelectionTarget)
    case noteCorrect(project: TicketID, message: TicketID)
    case filesAdd(project: TicketID, task: TicketID)
    case fileManage(FileManageIntent)
    case fileLookup(project: TicketID, task: TicketID)
    case sourceLookup(project: TicketID, task: TicketID)
    case handOut(HandOutIntent)
    case rowMenu(RowMenuIntent)
    case copyText(CopyTextIntent)
    case groupForm(GroupFormIntent)
    case bulkForm(BulkFormIntent)
    case workForm(WorkFormIntent)
    case reviewForm(ReviewFormIntent)
    case handoffForm(HandoffFormIntent)
    case openRequest(project: TicketID, request: TicketID)
    case openProject(TicketID)
    case nativeSheet(project: TicketID, sheet: NativeTicketSheet)
    case nativePage
    case view(query: TicketQuery, opened: [OpenedRecord])
    case savedView(SavedViewIntent)

    package var kind: TicketIntentKind {
        selectionOrTicketKind ?? noteOrFileKind ?? workflowKind ?? navigationKind
    }

    /// Which provider form kind handles this intent, or nil for non-form navigation/state intents.
    package var formKind: TicketFormKind? {
        TicketFormKind(rawValue: kind.rawValue)
    }

    private var selectionOrTicketKind: TicketIntentKind? {
        switch self {
        case .ticketSelection: .ticketSelection
        case .deselect: .deselect
        case .ticketChange: .ticketChange
        case .ticketForm: .ticketForm
        case .newTicket: .newTicket
        case .rowMenu: .rowMenu
        case .copyText: .copyText
        default: nil
        }
    }

    private var noteOrFileKind: TicketIntentKind? {
        switch self {
        case .note: .note
        case .noteCorrect: .noteCorrect
        case .filesAdd: .filesAdd
        case .fileManage: .fileManage
        case .fileLookup: .fileLookup
        case .sourceLookup: .sourceLookup
        case .handOut: .handOut
        default: nil
        }
    }

    private var workflowKind: TicketIntentKind? {
        switch self {
        case .groupForm: .groupForm
        case .bulkForm: .bulkForm
        case .workForm: .workForm
        case .reviewForm: .reviewForm
        case .handoffForm: .handoffForm
        default: nil
        }
    }

    private var navigationKind: TicketIntentKind {
        switch self {
        case .openRequest: .openRequest
        case .openProject: .openProject
        case .nativeSheet: .nativeSheet
        case .nativePage: .nativePage
        case .view: .view
        default: .savedView
        }
    }
}
