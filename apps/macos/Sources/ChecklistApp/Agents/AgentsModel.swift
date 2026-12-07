import ChecklistTransport
import Foundation
import Observation

struct AgentCoverage: Hashable, Sendable {
    let project: String?
    let generation: String?
    var visibleGrants: [OpaqueID: String] = [:]

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.project.opaqueID == rhs.project.opaqueID && lhs.generation == rhs.generation &&
            lhs.visibleGrants == rhs.visibleGrants
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(project.opaqueID)
        hasher.combine(generation)
        hasher.combine(visibleGrants)
    }
}

struct AgentPaging<Row: Sendable> {
    var page: AgentPage<Row>?
    var back: [String?] = []
    var cursor: String?

    mutating func set(_ page: AgentPage<Row>, move: AgentPageMove, cursor requested: String?) {
        switch move {
        case .first: back = []
        case .previous: _ = back.popLast()
        case .next: back.append(cursor)
        }
        cursor = requested
        self.page = page
    }

    func request(_ move: AgentPageMove) -> String? {
        switch move {
        case .first: nil
        case .next: page?.next
        case .previous: back.last ?? nil
        }
    }
}

enum AgentPageMove { case first, next, previous }

@MainActor @Observable
final class AgentsModel {
    private let windowID: UUID?

    init(windowID: UUID? = nil) { self.windowID = windowID }
    private(set) var coverage = AgentCoverage(project: nil, generation: nil)
    private(set) var machine: String?
    private(set) var session: AgentSession?
    private(set) var includeEnded = false
    private(set) var computers = AgentPaging<AgentComputer>()
    private(set) var sessions = AgentPaging<AgentSession>()
    private(set) var received = AgentPaging<AgentMessage>()
    private(set) var issue: String?
    private(set) var loading = false

    @ObservationIgnored private var manual: Task<Void, Never>?
    @ObservationIgnored private var stamp = UUID()
    @ObservationIgnored private var revoked: Set<OpaqueID> = []
    @ObservationIgnored private var client: ChecklistClient?

    private enum Level { case computers, sessions, received }

    func show(_ client: ChecklistClient, coverage: AgentCoverage) {
        guard self.client !== client || self.coverage != coverage else { return }
        if self.client !== client { revoked = [] }
        reset()
        self.client = client
        self.coverage = coverage
        refresh()
    }

    func hide() {
        reset()
        client = nil
    }

    func setMachine(_ machine: String?) {
        self.machine = machine
        session = nil
        sessions = .init()
        received = .init()
        run(from: .sessions)
    }

    func setSession(_ session: AgentSession) {
        self.session = session
        received = .init()
        run(from: .received)
    }

    func setIncludeEnded(_ value: Bool) {
        includeEnded = value
        if !value && session?.state != "current" {
            session = nil
            received = .init()
        }
        sessions = .init()
        run(from: .sessions)
    }

    func refresh() { run(from: .computers) }
    func pageComputers(_ move: AgentPageMove) { run(from: .computers, move: move) }
    func pageSessions(_ move: AgentPageMove) { run(from: .sessions, move: move) }
    func pageReceived(_ move: AgentPageMove) { run(from: .received, move: move) }

    func messageText(_ message: AgentMessage.ID, session: String, coverage: AgentCoverage) async throws -> String {
        func stillSelected() -> Bool {
            self.coverage == coverage && self.session?.identity == session.opaqueID &&
                !revoked.contains(message.projectID) && coverage.visibleGrants[message.projectID] != nil &&
                received.page?.rows.contains(where: { $0.id == message }) == true
        }
        guard let client, stillSelected() else { throw CancellationError() }
        let grant = coverage.visibleGrants[message.projectID]
        let text = try await AgentReads(client: client, windowID: windowID).messageText(session: session, message: message, generation: grant)
        try Task.checkCancellation()
        guard self.client === client, stillSelected() else { throw CancellationError() }
        return text
    }

    func reconcile(_ bootstrap: WorkspaceBootstrap?, changes: [ResourceInvalidation],
                   generation: ReconciliationGeneration, client: ChecklistClient) async throws {
        guard self.client === client else { return }
        let removals = changes.filter { ["grant_revoked", "scope_revoked"].contains($0.kind) }.compactMap(\.projectID)
        let affected = changes.filter {
            coverage.project == nil || $0.projectID == nil || $0.projectID.opaqueID == coverage.project.opaqueID
        }
        guard bootstrap != nil || !removals.isEmpty || !affected.isEmpty else { return }

        if bootstrap != nil || !removals.isEmpty {
            try generation.publish { invalidate(bootstrap: bootstrap != nil, removing: removals) }
        }
        await manual?.value
        guard self.client === client else { return }
        let receivedOnly = bootstrap == nil && removals.isEmpty && affected.allSatisfy {
            ["message", "delivery", "claim", "attempt", "task", "ticket", "status"].contains($0.entityKind ?? "")
        }
        if receivedOnly && session == nil { return }
        try await load(from: receivedOnly ? .received : .computers, move: nil, generation: generation,
                       client: client, stamp: stamp)
    }

    private func invalidate(bootstrap: Bool, removing removals: [String]) {
        if bootstrap { revoked = [] }
        revoked.formUnion(removals.map(\.opaqueID))
        reset()
        if let project = coverage.project.opaqueID, revoked.contains(project) {
            issue = "Project access was revoked."
        }
    }

    private func reset() {
        stamp = UUID()
        manual?.cancel()
        manual = nil
        machine = nil
        session = nil
        computers = .init()
        sessions = .init()
        received = .init()
        loading = false
        issue = nil
    }

    private func run(from level: Level, move: AgentPageMove? = nil) {
        guard let client else { return }
        manual?.cancel()
        let id = UUID()
        stamp = id
        manual = Task { [weak self] in
            guard let self else { return }
            try? await load(from: level, move: move, generation: nil, client: client, stamp: id)
        }
    }

    private func load(from level: Level, move: AgentPageMove?, generation: ReconciliationGeneration?,
                      client: ChecklistClient, stamp id: UUID) async throws {
        guard id == stamp, self.client === client, coverage.project.opaqueID.map({ !revoked.contains($0) }) != false else { return }
        let scope = coverage
        let reads = AgentReads(client: client, windowID: windowID)
        let selectedMachine = machine
        let priorSession = session
        let ended = includeEnded

        func publish(_ body: () -> Void) throws {
            try Task.checkCancellation()
            guard id == stamp, self.client === client else { throw CancellationError() }
            if let generation { try generation.publish(body) }
            else { body() }
        }

        try publish {
            loading = true
            issue = nil
        }
        do {
            var roster = computers
            var people = sessions
            var notes = received
            if level == .computers {
                try await Self.fetch(&roster, move: move ?? .first) {
                    try await reads.computers(project: scope.project, cursor: $0, generation: scope.generation)
                }
            }
            var person = priorSession
            if let machine = selectedMachine, level == .sessions || (level == .computers && move == nil) {
                func readSessions(_ cursor: String?) async throws -> AgentPage<AgentSession> {
                    try await reads.sessions(machine: machine, project: scope.project, includeEnded: ended,
                                             cursor: cursor, generation: scope.generation)
                }
                person = try await Self.refreshSessions(&people, selected: priorSession?.identity,
                                                        move: move ?? .first, read: readSessions)
                if person == nil { notes = .init() }
            }
            if let session = person?.id, level == .received || move == nil {
                try await Self.fetch(&notes, move: move ?? .first) {
                    try await reads.received(session: session, project: scope.project, cursor: $0,
                                             generation: scope.generation)
                }
            }
            try publish {
                computers = roster
                sessions = people
                session = person
                received = notes
                loading = false
            }
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            let stale = WatchIssue(error) == .stale
            try publish { showFailure(error, from: level, stale: stale) }
            if generation != nil, stale { throw error }
        }
    }

    private func showFailure(_ error: any Error, from level: Level, stale: Bool) {
        loading = false
        issue = ownerIssue(error)
        guard !stale else { return }
        if level == .computers { computers = .init() }
        if level != .received { sessions = .init(); session = nil }
        received = .init()
    }

    private static func refreshSessions(_ people: inout AgentPaging<AgentSession>, selected: OpaqueID?,
                                        move: AgentPageMove, read: (String?) async throws -> AgentPage<AgentSession>)
        async throws -> AgentSession? {
        try await fetch(&people, move: move, read: read)
        guard let selected else { return nil }
        if let session = people.page?.rows.first(where: { $0.identity == selected }) { return session }
        do {
            return try await lookup(selected, first: people.cursor == nil ? people.page : nil, read: read)
        } catch ClientError.refused(_, "CURSOR_RESET") {
            return try await lookup(selected, first: nil, read: read)
        }
    }

    private static func lookup(_ id: OpaqueID, first: AgentPage<AgentSession>?,
                               read: (String?) async throws -> AgentPage<AgentSession>) async throws -> AgentSession? {
        var page: AgentPage<AgentSession>
        if let first { page = first } else { page = try await read(nil) }
        var seen: Set<OpaqueID> = []
        while true {
            try Task.checkCancellation()
            if let session = page.rows.first(where: { $0.identity == id }) { return session }
            guard let cursor = page.next else { return nil }
            guard seen.insert(cursor.opaqueID).inserted else { throw ClientError.invalidResponse }
            page = try await read(cursor)
        }
    }

    private static func fetch<Row>(_ pages: inout AgentPaging<Row>, move: AgentPageMove,
                                   read: (String?) async throws -> AgentPage<Row>) async throws {
        let cursor = pages.request(move)
        do {
            let page = try await read(cursor)
            pages.set(page, move: move, cursor: cursor)
        } catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            let page = try await read(nil)
            pages.set(page, move: .first, cursor: nil)
        }
    }
}
