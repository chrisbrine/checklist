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
    var order = 0
    var fromList = false
    var tickets = Set<PageID>()
    var triages = Set<PageID>()
}

/// Only one Received panel exists. Scope every delivery and reply to its exact recipient.
struct ReceivedPanel {
    let recipient: ScopedKey
    var first: PageID?
    var deliveries = Set<PageID>()
    var messages = Set<PageID>()
    var tickets: [PageID: Bool] = [:]
}

struct PeoplePage {
    var computers: [ScopedKey: ComputerRecord] = [:]
    var sessions: [ScopedKey: SessionRecord] = [:]
    var panel: ReceivedPanel?
}

private enum PeopleList: Hashable {
    case roster, received, sessions(PageID?, PageID?, Bool)
    init(_ address: PageAddress) {
        if address.path.count == 3 { self = .received }
        else if address.path.count == 2 { self = .roster }
        else { self = .sessions(address.project, address.query["machine_id"].map(PageID.init), address.query["include_ended"] == "true") }
    }
}

/// The published list survives refresh failures. Only expanded session lists follow a selected row.
private struct PeopleRead {
    var wanted = 1
    var listed = Set<ScopedKey>()
    var count = 0
    var order = 0
    var id: UUID?
    var next: String?
    var draft: ReceivedPanel?
    var pending: [PeoplePage] = []

    var renewed: Self { Self(wanted: wanted, listed: listed) }
    var replacing: Bool { count == pending.count }

    func complete(for selected: ScopedKey?) -> Bool {
        // Match PagedList.#follow's four spare reads when an insertion pushes the open row down.
        guard next != nil, count < wanted + 4 else { return true }
        guard count >= wanted else { return false }
        guard replacing, let selected, listed.contains(selected) else { return true }
        return pending.contains { $0.sessions[selected] != nil }
    }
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
    private var reads: [PeopleList: PeopleRead] = [:]
    private var order = 0
    private var rosterProject: PageID?
    private(set) var selected: ScopedKey?

    mutating func begin(_ address: PageAddress) -> Bool {
        let list = PeopleList(address), cursor = address.query["cursor"]
        if list == .roster, cursor == nil, rosterProject != address.project {
            self = DisplayedPeople()
            rosterProject = address.project
        }
        if let rosterProject, address.project != rosterProject { return false }
        if list == .received { return beginReceived(address, cursor: cursor) }
        return startRead(address, list: list, cursor: cursor)
    }

    private mutating func beginReceived(_ address: PageAddress, cursor: String?) -> Bool {
        guard let project = address.project else { return false }
        let key = ScopedKey(project: project, id: PageID(address.path[1]))
        guard sessions[key] != nil else { return false }
        if let message = address.query["message_id"] { return hasMessage(PageID(message), session: key.id, project: project) }
        if selected != key {
            guard cursor == nil else { return false }
            select(key)
        }
        return startRead(address, list: .received, cursor: cursor)
    }

    private mutating func startRead(_ address: PageAddress, list: PeopleList, cursor: String?) -> Bool {
        var read = reads[list] ?? PeopleRead()
        if let cursor {
            guard read.next == cursor else { return false }
            if list != .received, read.pending.isEmpty { read.wanted = read.count + 1 }
        } else {
            read = read.renewed
        }
        if read.pending.isEmpty {
            order += 1
            read.order = order
        }
        read.id = address.readID
        reads[list] = read
        return true
    }

    private mutating func select(_ key: ScopedKey?) {
        selected = key
        panel = nil
        reads[.received] = nil
    }

    func receivedBase(_ recipient: ScopedKey, for address: PageAddress) throws -> ReceivedPanel {
        if address.query["cursor"] == nil { return ReceivedPanel(recipient: recipient) }
        guard let prior = reads[.received]?.draft ?? panel, prior.recipient == recipient else { throw PageRefusal() }
        return prior
    }

    /// Only the reader knows which open deliveries it followed. Never promote an in-flight continuation.
    mutating func showReceived(_ request: PageRequest) throws {
        guard let read = reads[.received], read.id == nil, let draft = read.draft, selected == draft.recipient,
              draft.recipient.project == PageID(request.text("project_id")),
              draft.recipient.id == PageID(request.text("session_id")),
              draft.first == PageID(request.text("first_delivery_id")),
              read.next == request.text("next_cursor") else { throw PageRefusal() }
        panel = draft
        reads[.received]?.draft = nil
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
        guard selected == recipient, let record = sessions[recipient], record.isCurrent else { throw PageRefusal() }
        if let ticket {
            guard panel?.recipient == recipient, panel?.tickets[ticket] == true else { throw PageRefusal() }
        }
        return PeopleNoteTarget(project: project, session: session, ticket: ticket, sessionLabel: record.label)
    }

    func computerTarget(action: PeopleComputerAction, project: PageID, machine: PageID, session: PageID) throws -> PeopleComputerTarget {
        let key = ScopedKey(project: project, id: session)
        guard machine != Self.unknownMachine, selected == key,
              let computer = computers[.init(project: project, id: machine)],
              let current = sessions[key], current.isCurrent, current.machine == machine
        else { throw PageRefusal() }
        return PeopleComputerTarget(
            action: action, project: project, machine: machine, session: session, label: computer.label, nameSource: computer.nameSource
        )
    }

    mutating func keep(_ projects: Set<PageID>) {
        if let rosterProject, !projects.contains(rosterProject) { self = .init(); return }
        // A grant change invalidates every cursor and in-flight answer, but not retained list depths.
        reads = reads.filter { list, _ in
            guard case .sessions(let project?, _, _) = list else { return true }
            return projects.contains(project)
        }.mapValues { read in
            PeopleRead(wanted: read.wanted, listed: read.listed.filter { projects.contains($0.project) })
        }
        computers = computers.filter { projects.contains($0.key.project) }
        sessions = sessions.filter { projects.contains($0.key.project) }
        if let selected, sessions[selected] == nil { select(nil) }
    }

    mutating func install(_ page: PeoplePage, for address: PageAddress, next: String?) throws {
        let list = PeopleList(address)
        guard var read = reads[list], read.id == address.readID else { throw PageRefusal() }
        read.id = nil
        read.next = next
        if let received = page.panel {
            if next == nil { panel = received }
            read.draft = next == nil ? nil : received
        } else {
            accumulate(page, list: list, read: &read)
        }
        reads[list] = read
    }

    private mutating func accumulate(_ page: PeoplePage, list: PeopleList, read: inout PeopleRead) {
        read.count += 1
        read.pending.append(page)
        if read.complete(for: selected) {
            if read.replacing {
                replace(list, order: read.order, pages: read.pending)
                read.listed.removeAll()
            }
            for part in read.pending {
                if case .sessions = list { read.listed.formUnion(part.sessions.keys) }
                merge(part, order: read.order)
            }
            read.pending.removeAll()
            read.wanted = max(read.wanted, read.count)
            if let selected, sessions[selected] == nil { select(nil) }
        }
    }

    private mutating func merge(_ page: PeoplePage, order: Int) {
        computers.merge(page.computers) { _, new in new }
        for (key, var row) in page.sessions {
            row.order = order
            if let old = sessions[key] {
                let listed = old.machine == row.machine && (old.fromList || row.fromList)
                if old.order > order { row = old }
                if listed { row.fromList = true }
            }
            sessions[key] = row
        }
    }

    private mutating func replace(_ list: PeopleList, order: Int, pages: [PeoplePage]) {
        switch list {
        case .received: break
        case .sessions(let project, let machine, let ended):
            sessions = sessions.filter { key, row in
                if let project, key.project != project { return true }
                if let machine, (row.machine ?? Self.unknownMachine) != machine { return true }
                return row.order > order || (!ended && !row.isCurrent)
            }
        case .roster: replaceRoster(pages, order: order)
        }
    }

    private mutating func replaceRoster(_ pages: [PeoplePage], order: Int) {
        computers.removeAll()
        let previewed = Set(pages.flatMap { $0.sessions.keys })
        for page in pages { computers.merge(page.computers) { _, new in new } }
        reads = reads.filter { key, _ in
            guard case .sessions(let project?, let machine?, _) = key else { return true }
            return computers[ScopedKey(project: project, id: machine)] != nil
        }
        sessions = sessions.filter { key, row in
            let machine = ScopedKey(project: key.project, id: row.machine ?? Self.unknownMachine)
            guard let preview = computers[machine] else { return false }
            return row.order > order || (row.fromList && (preview.partial || !row.isCurrent || previewed.contains(key)))
        }
    }
}
