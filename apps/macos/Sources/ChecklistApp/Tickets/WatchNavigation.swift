import Foundation

enum WatchTab: String, CaseIterable { case tickets = "Tickets", epics = "Epics" }
enum TicketPanel: String, CaseIterable {
    case summary = "Summary", history = "History & notes", attachments = "Attachments", evidence = "Work & evidence"
}

enum WatchDestination: Hashable {
    case ticket(WatchID), triage(WatchID), batch(WatchID), epic(WatchID), project(WatchID)
    case evidence(EvidenceTarget)

    var id: WatchID {
        switch self {
        case .ticket(let id), .triage(let id), .batch(let id), .epic(let id), .project(let id): id
        case .evidence(let target): target.ticket
        }
    }
}

enum WatchFocus: Hashable {
    case search, pane, details, row(WatchDestination), members(WatchID)
}

struct WatchNavigation {
    struct Entry: Equatable {
        let destination: WatchDestination
        let source: WatchFocus
        var panel: TicketPanel = .summary
        var archived = false
        var cursors: [String] = []
    }

    private(set) var entries: [Entry] = []
    private(set) var focus: WatchFocus = .search
    private(set) var focusRevision = 0
    var current: Entry? { entries.last }

    mutating func open(_ destination: WatchDestination, source: WatchFocus) {
        guard entries.count < 16, current?.destination != destination else { return }
        entries.append(.init(destination: destination, source: source))
        requestFocus(.pane)
    }

    mutating func back() {
        guard let previous = entries.popLast() else { return }
        requestFocus(previous.source)
    }

    mutating func close(restoreFocus: Bool = true) {
        let source = entries.first?.source
        entries = []
        requestFocus(restoreFocus ? source ?? .search : .search)
    }

    mutating func setPanel(_ panel: TicketPanel) {
        guard !entries.isEmpty else { return }
        entries[entries.count - 1].panel = panel
        entries[entries.count - 1].cursors = []
        requestFocus(.details)
    }

    mutating func setArchived(_ archived: Bool) {
        guard !entries.isEmpty else { return }
        entries[entries.count - 1].archived = archived
        entries[entries.count - 1].cursors = []
        if let entry = current { requestFocus(.members(entry.destination.id)) }
    }

    mutating func advance(_ cursor: String) {
        guard !entries.isEmpty else { return }
        entries[entries.count - 1].cursors.append(cursor)
    }

    mutating func previousPage() {
        guard current?.cursors.isEmpty == false else { return }
        entries[entries.count - 1].cursors.removeLast()
    }

    mutating func resetCurrentPage() {
        guard !entries.isEmpty else { return }
        entries[entries.count - 1].cursors = []
    }

    mutating func resetPages() {
        for index in entries.indices { entries[index].cursors = [] }
    }

    private mutating func requestFocus(_ focus: WatchFocus) {
        self.focus = focus
        focusRevision += 1
    }
}
