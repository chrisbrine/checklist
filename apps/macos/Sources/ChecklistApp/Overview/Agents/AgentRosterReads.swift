import ChecklistWatchCore
import ChecklistTransport
import Foundation

package struct AgentRosterReads: Sendable {
    package let client: ChecklistClient
    package let windowID: UUID?

    package init(client: ChecklistClient, windowID: UUID?) {
        self.client = client
        self.windowID = windowID
    }

    package func roster(_ coverage: AgentCoverage, includeQuiet: Bool, cursor: String?) async throws -> AgentPage<AgentRosterProject> {
        var arguments = [URLQueryItem(name: "limit", value: "25")]
        if includeQuiet { arguments.append(.init(name: "include_quiet", value: "true")) }
        if let cursor { arguments.append(.init(name: "cursor", value: cursor)) }
        let data = try await read(["v1", "agents", "roster"], project: coverage.project,
                                  generation: coverage.generation, arguments: arguments)
        let rows = try data.requireArray("items").map(AgentRosterProject.init)
        try ensureDistinctAgents(rows.map(\.identity))
        guard rows.allSatisfy({ coverage.covers($0.id) }) else { throw ClientError.invalidResponse }
        let visible = rows.filter { !$0.computers.isEmpty }
            .sorted { agentOrder($0.name, $0.id, $1.name, $1.id) }
        return try AgentPage(data, rows: visible)
    }

    package func overview(_ selection: AgentSelection, coverage: AgentCoverage) async throws -> AgentSessionOverview {
        let project = selection.projectID
        let session = selection.sessionID
        let generation = coverage.grant(project)
        let data = try await read(["v1", "agents", session, "overview"], project: project, generation: generation)
        return try AgentSessionOverview(data, session: session, project: project)
    }

    private func read(_ path: [String], project: String?, generation: String?,
                      arguments: [URLQueryItem] = []) async throws -> WatchValue {
        var args = arguments
        if let project { args.append(.init(name: "project_id", value: project)) }
        let query = ProjectionQuery(path, arguments: args, projectID: project, scopeGeneration: generation)
        return try await client.read(query.forWorkspaceReader(windowID)).decode(WatchValue.self)
    }
}

package protocol LegacyAgentReads: Sendable {
    var client: ChecklistClient { get }
    var windowID: UUID? { get }

    func computers(project: String?, cursor: String?, generation: String?) async throws -> AgentPage<AgentComputer>
    func sessions(machine: String, project: String?, includeEnded: Bool, cursor: String?,
                  generation: String?) async throws -> AgentPage<AgentSession>
}

package struct AgentRosterPages: Sendable {
    package let paging: AgentPaging<AgentRosterEntry>
    package let entries: [AgentRosterEntry]
    package let legacy: Bool

    package init(paging: AgentPaging<AgentRosterEntry> = .init(), entries: [AgentRosterEntry] = [], legacy: Bool = false) {
        self.entries = entries
        self.paging = paging
        self.legacy = legacy
    }

    package func fetch(
        _ move: AgentPageMove, probe: Bool, primary: @Sendable (String?) async throws -> AgentPage<AgentRosterProject>,
        fallback: @Sendable () async throws -> [AgentRosterProject]
    ) async throws -> Self {
        if move != .first && paging.page != nil { return local(move) }
        if probe || !legacy {
            do {
                let projects = try await primaryProjects(primary)
                try ensureDistinctAgents(projects.map(\.identity))
                return Self(entries: AgentRosterEntry.ordered(projects)).local(.first)
            } catch let error as ClientError where error.isUnavailableProjection { }
        }
        let projects = try await fallback()
        return Self(entries: AgentRosterEntry.ordered(projects), legacy: true).local(.first)
    }

    private func primaryProjects(_ read: (String?) async throws -> AgentPage<AgentRosterProject>) async throws -> [AgentRosterProject] {
        do { return try await allAgentRows(read) }
        catch ClientError.refused(_, "CURSOR_RESET") { return try await allAgentRows(read) }
    }

    private func local(_ move: AgentPageMove) -> Self {
        var result = paging
        let cursor = paging.request(move)
        let offset = cursor.flatMap(Int.init) ?? 0
        let end = min(entries.count, offset + 25)
        let next = end < entries.count ? String(end) : nil
        result.set(AgentPage(rows: Array(entries[offset..<end]), next: next), move: move, cursor: cursor)
        return .init(paging: result, entries: entries, legacy: legacy)
    }
}

package struct LegacyAgentRoster: Sendable {
    private let reads: any LegacyAgentReads
    private let coverage: AgentCoverage
    private let now: Date

    package init(reads: any LegacyAgentReads, coverage: AgentCoverage, now: Date) {
        self.reads = reads
        self.coverage = coverage
        self.now = now
    }

    package func projects(includeQuiet: Bool) async throws -> [AgentRosterProject] {
        var result: [AgentRosterProject] = []
        for id in coverage.projectIDs {
            try Task.checkCancellation()
            let project = AgentProjectIdentity(id: id, name: coverage.projectNames[id.opaqueID] ?? id)
            let computers = try await computers(in: project.id)
            if !computers.isEmpty { result.append(.init(project: project, computers: computers)) }
        }
        let active = Set(result.flatMap(\.computers).flatMap(\.agents).filter(\.active).map(\.session.identity))
        return result.compactMap { project in
            let computers = project.computers.compactMap { $0.legacyVisible(active: active, includeQuiet: includeQuiet) }
            return computers.isEmpty ? nil : AgentRosterProject(project: project.project, computers: computers)
        }.sorted { agentOrder($0.name, $0.id, $1.name, $1.id) }
    }

    private func computers(in project: String) async throws -> [AgentRosterComputer] {
        let generation = coverage.grant(project)
        let machines = try await allAgentRows { cursor in
            try await reads.computers(project: project, cursor: cursor, generation: generation)
        }
        try ensureDistinctAgents(machines.map(\.identity))
        var result: [AgentRosterComputer] = []
        for computer in machines {
            let agents = try await agents(on: computer.id, in: project)
            if !agents.isEmpty { result.append(.init(legacy: computer, agents: agents)) }
        }
        try ensureDistinctAgents(result.flatMap { $0.agents.map(\.session.identity) })
        return result
    }

    private func agents(on machine: String, in project: String) async throws -> [AgentRosterAgent] {
        let generation = coverage.grant(project)
        let sessions = try await allAgentRows { cursor in
            try await reads.sessions(machine: machine, project: project, includeEnded: false,
                                     cursor: cursor, generation: generation)
        }
        var result: [AgentRosterAgent] = []
        for session in sessions {
            let work = try await work(for: session.id, in: project)
            result.append(AgentRosterAgent(legacy: session, work: work, now: now))
        }
        return result
    }

    private func work(for session: String, in project: String) async throws -> [AgentWorkItem] {
        let query = WatchQuery(project: project, actualAssignee: session)
        let generation = coverage.grant(project)
        let pages = try await allAgentRows { cursor in
            let read = try query.request(cursor: cursor, generation: generation).forWorkspaceReader(reads.windowID)
            let projection = try await reads.client.read(read).decode(WatchValue.self)
            let page = try WatchTicketPage(projection, project: project, excluding: [])
            return AgentPage(rows: [page], next: page.next)
        }
        var result: [AgentWorkItem] = []
        for row in unique(pages.flatMap(\.tasks)) where !AgentTicket.closed(row.category) {
            let attempt = try await exactAttempt(row, session: session, generation: generation)
            result.append(AgentWorkItem(ticket: row, attempt: attempt))
        }
        result += unique(pages.flatMap(\.triages)).filter { holdsOrchestration($0, session: session) }.map(AgentWorkItem.init(triage:))
        return result
    }

    private func exactAttempt(_ row: WatchRow, session: String, generation: String?) async throws -> WatchValue? {
        guard let revision = row.value["revision"].integer, let attempt = row.value["active_attempt_id"].string else { return nil }
        let query = OwnerTicketContextQuery(ticket: row.id, revision: revision, generation: generation)
        let records = try await allAgentRows { cursor in
            guard let context = try await query.read(using: reads.client, cursor: cursor, reader: reads.windowID) else {
                return AgentPage<WatchValue>(rows: [])
            }
            let exact = context.rows("attempts").first { record in
                record["id"].string.opaqueID == attempt.opaqueID && record["session_id"].string.opaqueID == session.opaqueID &&
                    record["state"].string == "active"
            }
            if let exact { return AgentPage(rows: [exact]) }
            return AgentPage(rows: [], next: context.next)
        }
        return records.first
    }

    private func holdsOrchestration(_ row: WatchRow, session: String) -> Bool {
        let orchestration = row.value["orchestration"]
        return orchestration["state"].string == "active" && orchestration["session_id"].string.opaqueID == session.opaqueID &&
            row.value["orchestration_connection"].string == "current"
    }

    private func unique(_ rows: [WatchRow]) -> [WatchRow] {
        var seen: Set<WatchID> = []
        return rows.filter { seen.insert($0.id).inserted }
    }
}

func allAgentRows<Row>(_ fetch: (String?) async throws -> AgentPage<Row>) async throws -> [Row] where Row: Sendable {
    var cursor: String?
    var seen: Set<OpaqueID> = []
    var rows: [Row] = []
    repeat {
        try Task.checkCancellation()
        let page = try await fetch(cursor)
        rows += page.rows
        cursor = page.next
        if let cursor, !seen.insert(cursor.opaqueID).inserted { throw ClientError.invalidResponse }
    } while cursor != nil
    return rows
}
