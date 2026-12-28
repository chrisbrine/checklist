import ChecklistSharedWeb
import Foundation

struct ScopedKey: Hashable, Sendable {
    let project: PageID
    let id: PageID
}

struct ComputerRecord {
    let label: String
    let nameSource: PeopleNameSource
    let partial: Bool
}

struct SessionRecord {
    let label: String
    let machine: PageID?
    let isCurrent: Bool
    var fromList = false
    var tickets = Set<PageID>()
    var triages = Set<PageID>()
}

/// Only one Received panel exists. Scope every delivery and reply to its exact recipient.
struct ReceivedPanel {
    let recipient: ScopedKey
    var next: String?
    var messages = Set<PageID>()
    var tickets: [PageID: Bool] = [:]
}

/// Decode into a temporary value before replacing any part of the view.
struct DisplayedPeople {
    static let unknownMachine = PageID("unknown")
    static let currentLifecycles: Set<String> = ["current", "active", "quiet", "connected"]
    static let openCategories: Set<String> = ["queued", "active", "blocked", "review", "parked"]
    static let workRoles: Set<String> = ["implementer", "reviewer", "orchestrator"]
    static let observations: Set<String> = ["observed", "unknown"]
    static let activities: Set<String> = ["active", "quiet"]
    static let maxPreviewScalars = 2_048

    var computers: [ScopedKey: ComputerRecord] = [:]
    var sessions: [ScopedKey: SessionRecord] = [:]
    var panel: ReceivedPanel?
    private var request: (recipient: ScopedKey, id: UUID)?
    private var rosterKeys = Set<ScopedKey>()

    mutating func beginReceived(_ address: PageAddress, for key: ScopedKey) -> Bool {
        guard sessions[key] != nil else { return false }
        if let message = address.query["message_id"] {
            return hasMessage(PageID(message), session: key.id, project: key.project)
        }
        if let cursor = address.query["cursor"] {
            guard panel?.recipient == key, panel?.next == cursor else { return false }
        }
        if panel?.recipient != key { panel = nil }
        request = (key, address.readID)
        return true
    }

    func hasMessage(_ message: PageID, session: PageID, project: PageID) -> Bool {
        panel?.recipient == ScopedKey(project: project, id: session) && panel?.messages.contains(message) == true
    }

    func hasTicket(_ ticket: PageID, in project: PageID) -> Bool {
        if panel?.recipient.project == project, panel?.tickets[ticket] != nil { return true }
        return sessions.contains { $0.key.project == project && $0.value.tickets.contains(ticket) }
    }

    func hasTriage(_ triage: PageID, in project: PageID) -> Bool {
        sessions.contains { $0.key.project == project && $0.value.triages.contains(triage) }
    }

    func hasSession(_ session: PageID, in project: PageID) -> Bool {
        sessions[.init(project: project, id: session)] != nil
    }

    func hasWork(_ session: PageID, in project: PageID) -> Bool {
        guard let record = sessions[.init(project: project, id: session)] else { return false }
        return !record.tickets.isEmpty || !record.triages.isEmpty
    }

    func hasComputer(_ machine: PageID, in project: PageID) -> Bool {
        computers[.init(project: project, id: machine)] != nil
    }

    func noteTarget(project: PageID, session: PageID, ticket: PageID?) throws -> PeopleNoteTarget {
        let recipient = ScopedKey(project: project, id: session)
        guard let record = sessions[recipient], record.isCurrent else { throw PageRefusal() }
        if let ticket {
            guard panel?.recipient == recipient, panel?.tickets[ticket] == true else { throw PageRefusal() }
        }
        return PeopleNoteTarget(project: project, session: session, ticket: ticket, sessionLabel: record.label)
    }

    func computerTarget(action: PeopleComputerAction, project: PageID, machine: PageID, session: PageID) throws -> PeopleComputerTarget {
        let key = ScopedKey(project: project, id: session)
        guard machine != Self.unknownMachine, (request?.recipient ?? panel?.recipient) == key,
              let computer = computers[.init(project: project, id: machine)],
              let current = sessions[key], current.isCurrent, current.machine == machine
        else { throw PageRefusal() }
        return PeopleComputerTarget(
            action: action, project: project, machine: machine, session: session, label: computer.label, nameSource: computer.nameSource
        )
    }

    mutating func keep(_ projects: Set<PageID>) {
        request = nil
        rosterKeys = rosterKeys.filter { projects.contains($0.project) }
        computers = computers.filter { projects.contains($0.key.project) }
        sessions = sessions.filter { projects.contains($0.key.project) }
        if let panel, !projects.contains(panel.recipient.project) { self.panel = nil }
    }

    mutating func install(_ staged: DisplayedPeople, for address: PageAddress, more: Bool) throws {
        let first = address.query["cursor"] == nil
        if let next = staged.panel {
            guard request?.id == address.readID, request?.recipient == next.recipient,
                  sessions[next.recipient] != nil else { throw PageRefusal() }
            request = nil
            installPanel(next, first: first)
            return
        }
        if address.path == ["agents", "roster"] {
            installRoster(staged, first: first, more: more)
        } else {
            replaceList(for: address)
        }
        sessions.merge(staged.sessions) { previous, newest in
            // A session in both lists may fall below the next preview's cutoff.
            var row = newest
            if previous.machine == row.machine && previous.fromList { row.fromList = true }
            return row
        }
        if let panel, sessions[panel.recipient] == nil { self.panel = nil }
        if let request, sessions[request.recipient] == nil { self.request = nil }
    }

    /// A clipped roster is not a census of the expanded session list. Only a
    /// complete preview, a refreshed list, or removal of the machine retires it.
    private mutating func installRoster(_ staged: DisplayedPeople, first: Bool, more: Bool) {
        if first { rosterKeys.removeAll() }
        rosterKeys.formUnion(staged.computers.keys)
        computers.merge(staged.computers) { _, newest in newest }
        if !more { computers = computers.filter { rosterKeys.contains($0.key) } }
        sessions = sessions.filter { key, row in
            let machine = ScopedKey(project: key.project, id: row.machine ?? Self.unknownMachine)
            guard let preview = staged.computers[machine] else { return computers[machine] != nil }
            return row.fromList && (preview.partial || !row.isCurrent || staged.sessions[key] != nil)
        }
    }

    private mutating func replaceList(for address: PageAddress) {
        guard address.query["cursor"] == nil else { return }
        let ended = address.query["include_ended"] == "true"
        let machine = address.query["machine_id"].map(PageID.init)
        sessions = sessions.filter { key, record in
            if let project = address.project, key.project != project { return true }
            if let machine, (record.machine ?? Self.unknownMachine) != machine { return true }
            return !ended && !record.isCurrent
        }
    }

    private mutating func installPanel(_ next: ReceivedPanel, first: Bool) {
        if !first, panel?.recipient == next.recipient {
            panel?.next = next.next
            panel?.messages.formUnion(next.messages)
            panel?.tickets.merge(next.tickets) { previous, current in previous && current }
        } else {
            panel = next
        }
    }
}
