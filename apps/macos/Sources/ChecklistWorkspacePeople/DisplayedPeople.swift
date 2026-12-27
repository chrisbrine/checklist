import ChecklistSharedWeb

struct ScopedKey: Hashable, Sendable {
    let project: PageID
    let id: PageID
}

struct ComputerRecord {
    let label: String
    let nameSource: PeopleNameSource
}

struct SessionRecord {
    let label: String
    let machine: PageID?
    let isCurrent: Bool
    var tickets = Set<PageID>()
    var triages = Set<PageID>()
}

/// Only one Received panel exists. Scope every delivery and reply to its exact recipient.
struct ReceivedPanel {
    let recipient: ScopedKey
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

    func computerTarget(action: PeopleComputerAction, project: PageID, machine: PageID) throws -> PeopleComputerTarget {
        guard machine != Self.unknownMachine,
              let computer = computers[.init(project: project, id: machine)],
              sessions.contains(where: { $0.key.project == project && $0.value.machine == machine })
        else { throw PageRefusal() }
        return PeopleComputerTarget(
            action: action, project: project, machine: machine, label: computer.label, nameSource: computer.nameSource
        )
    }

    mutating func keep(_ projects: Set<PageID>) {
        computers = computers.filter { projects.contains($0.key.project) }
        sessions = sessions.filter { projects.contains($0.key.project) }
        if let panel, !projects.contains(panel.recipient.project) { self.panel = nil }
    }

    mutating func install(_ staged: DisplayedPeople, for address: PageAddress) {
        let first = address.query["cursor"] == nil
        if let next = staged.panel {
            installPanel(next, first: first)
            return
        }
        if first && address.path == ["agents", "roster"] {
            computers = [:]
            sessions = [:]
        } else if first, let project = address.project, let machine = address.query["machine_id"] {
            let includeEnded = address.query["include_ended"] == "true"
            sessions = sessions.filter { key, record in
                key.project != project || (record.machine ?? Self.unknownMachine) != PageID(machine)
                    || (!includeEnded && !record.isCurrent)
            }
        }
        computers.merge(staged.computers) { _, newest in newest }
        sessions.merge(staged.sessions) { _, newest in newest }
        if let panel, sessions[panel.recipient] == nil { self.panel = nil }
    }

    private mutating func installPanel(_ next: ReceivedPanel, first: Bool) {
        if !first, panel?.recipient == next.recipient {
            panel?.messages.formUnion(next.messages)
            panel?.tickets.merge(next.tickets) { previous, current in previous && current }
        } else {
            panel = next
        }
    }
}
