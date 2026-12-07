import ChecklistOwner

import Foundation

package enum WatchTab: String, CaseIterable { case tickets = "Tickets", epics = "Epics" }
package enum TicketPanel: String, CaseIterable {
    case summary = "Summary", history = "History & notes", attachments = "Attachments", evidence = "Work & evidence"
}

package enum WatchDestination: Hashable {
    case ticket(WatchID), triage(WatchID), batch(WatchID), epic(WatchID), project(WatchID)
    case evidence(EvidenceTarget)

    package var id: WatchID {
        switch self {
        case .ticket(let id), .triage(let id), .batch(let id), .epic(let id), .project(let id): id
        case .evidence(let target): target.ticket
        }
    }
}

package enum WatchFocus: Hashable {
    case search, pane, details, row(WatchDestination), members(WatchID)
}

package struct WatchNavigation {
    package struct Entry {
        package let destination: WatchDestination
        package let source: WatchFocus
        package var panel: TicketPanel = .summary
        package var archived = false
        package var cursors: [String] = []
    }

    package init() {}

    package private(set) var entries: [Entry] = []
    package private(set) var focus: WatchFocus = .search
    package private(set) var focusRevision = 0
    package var current: Entry? { entries.last }

    package mutating func open(_ destination: WatchDestination, source: WatchFocus) {
        guard entries.count < 16, current?.destination != destination else { return }
        entries.append(.init(destination: destination, source: source))
        requestFocus(.pane)
    }

    package mutating func back() {
        guard let previous = entries.popLast() else { return }
        requestFocus(previous.source)
    }

    package mutating func close(restoreFocus: Bool = true) {
        let source = entries.first?.source
        entries = []
        requestFocus(restoreFocus ? source ?? .search : .search)
    }

    package mutating func setPanel(_ panel: TicketPanel) {
        guard !entries.isEmpty else { return }
        entries[entries.count - 1].panel = panel
        entries[entries.count - 1].cursors = []
        requestFocus(.details)
    }

    package mutating func setArchived(_ archived: Bool) {
        guard !entries.isEmpty else { return }
        entries[entries.count - 1].archived = archived
        entries[entries.count - 1].cursors = []
        if let entry = current { requestFocus(.members(entry.destination.id)) }
    }

    package mutating func advance(_ cursor: String) {
        guard !entries.isEmpty else { return }
        entries[entries.count - 1].cursors.append(cursor)
    }

    package mutating func previousPage() {
        guard current?.cursors.isEmpty == false else { return }
        entries[entries.count - 1].cursors.removeLast()
    }

    package mutating func resetCurrentPage() {
        guard !entries.isEmpty else { return }
        entries[entries.count - 1].cursors = []
    }

    package mutating func resetPages() {
        for index in entries.indices { entries[index].cursors = [] }
    }

    private mutating func requestFocus(_ focus: WatchFocus) {
        self.focus = focus
        focusRevision += 1
    }
}
