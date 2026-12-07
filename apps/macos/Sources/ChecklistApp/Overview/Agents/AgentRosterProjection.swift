import ChecklistOwner
import ChecklistWatchCore
import ChecklistTransport
import Foundation

package struct AgentStatedRole: Sendable {
    package let role: String
    package let note: String?
    package let statedAt: String?

    package init?(_ row: WatchValue) throws {
        if row == .null { return nil }
        role = try row.requiredText("role")
        guard ["orchestrator", "implementer", "reviewer", "tester", "planner", "other"].contains(role) else {
            throw ClientError.invalidResponse
        }
        note = row["note"].string
        statedAt = row["stated_at"].string
    }
}

package struct AgentWorkItem: Sendable {
    package enum Kind: String, Hashable, Sendable { case ticket, triage }

    package let kind: Kind
    package let id: WatchID
    package let key: String
    package let title: String
    package let status: String
    package let role: String?
    package let statedRole: AgentStatedRole?
    package let since: String?

    package var roleSummary: String? {
        let parts = [role.map(label), statedRole.map { "stated: \(label($0.role))" }].compactMap { $0 }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    package init?(_ row: WatchValue, project: String) throws {
        guard row["project_id"] == .null || row["project_id"].string.opaqueID == project.opaqueID,
              let kind = Kind(rawValue: try row.requiredText("kind")) else {
            throw ClientError.invalidResponse
        }
        self.kind = kind
        id = try WatchID(project, row.requiredText("id"))
        key = try row.requiredText("key")
        title = try row.requiredText("title")
        status = try row.requiredText("status")
        if kind == .ticket && AgentTicket.closed(status.lowercased()) { return nil }
        role = row["role"].string
        guard role.map({ ["implementer", "reviewer", "orchestrator"].contains($0) }) != false else {
            throw ClientError.invalidResponse
        }
        statedRole = try AgentStatedRole(row["stated_role"])
        since = row["since"].string
    }

    package init(ticket row: WatchRow, attempt: WatchValue?) {
        kind = .ticket
        id = row.id
        key = row.value["key"].string ?? row.id.id
        title = row.title
        status = row.status
        role = switch attempt?["phase"].string {
        case "implementation": "implementer"
        case "review": "reviewer"
        default: nil
        }
        statedRole = nil
        since = attempt?["started_at"].string
    }

    package init(triage row: WatchRow) {
        kind = .triage
        id = row.id
        key = row.title
        title = row.title
        status = row.status
        role = "orchestrator"
        statedRole = nil
        since = row.value["orchestration"]["started_at"].string
    }

    package static func newestFirst(_ rows: [Self]) -> [Self] {
        rows.map { (row: $0, date: AgentWireTime.date($0.since) ?? .distantPast) }.sorted {
            if $0.date != $1.date { return $0.date > $1.date }
            return agentOrder($0.row.kind.rawValue, $0.row.id.id, $1.row.kind.rawValue, $1.row.id.id)
        }.map(\.row)
    }
}

package struct AgentRosterAgent: Sendable {
    package let session: AgentSession
    package private(set) var active: Bool
    package let statedRole: AgentStatedRole?
    package let work: [AgentWorkItem]

    package init(_ row: WatchValue, project: String) throws {
        session = try AgentSession(roster: row)
        active = session.state == "active"
        statedRole = try AgentStatedRole(row["stated_role"])
        work = try AgentWorkItem.newestFirst(row.requireArray("work").compactMap { try AgentWorkItem($0, project: project) })
    }

    package init(legacy session: AgentSession, work: [AgentWorkItem], now: Date) {
        self.session = session
        let observed = AgentWireTime.date(session.lastSeen)
        active = !work.isEmpty || observed.map { $0 <= now && now.timeIntervalSince($0) <= 2 * 60 * 60 } == true
        statedRole = nil
        self.work = AgentWorkItem.newestFirst(work)
    }

    package static func ordered(_ agents: [Self]) -> [Self] {
        agents.sorted {
            if $0.active != $1.active { return $0.active }
            return agentOrder($0.session.label, $0.session.id, $1.session.label, $1.session.id)
        }
    }

    func marked(active: Bool) -> Self {
        var copy = self
        copy.active = active
        return copy
    }
}

package struct AgentRosterComputer: Sendable {
    package let id: String
    package let label: String
    package let nameHelp: String?
    package let physicalComputerID: String?
    package let platform: String
    package let legacyIssuer: String?
    package let lastSeen: String?
    package private(set) var agents: [AgentRosterAgent]
    package var identity: OpaqueID { id.opaqueID }

    package init(_ row: WatchValue, project: String?) throws {
        if let host = row["computer_id"].string {
            guard !host.isEmpty else { throw ClientError.invalidResponse }
            id = host
            label = AgentComputer.meaningfulName([row["name"].string]) ?? AgentComputer.unnamed
            nameHelp = nil
            physicalComputerID = Self.physicalID(host, source: row["name_source"].string)
            legacyIssuer = nil
        } else {
            id = try row.requiredText("machine_id")
            let display = AgentComputer.legacyDisplay(row, id: id)
            label = display.label
            nameHelp = display.help
            physicalComputerID = nil
            legacyIssuer = id == "unknown" ? nil : id
        }
        platform = row["platform"].string ?? "unknown"
        lastSeen = row["last_seen"].string
        agents = try project.map { project in
            try AgentRosterAgent.ordered(row.requireArray("agents").map { try AgentRosterAgent($0, project: project) })
        } ?? []
        try ensureDistinctAgents(agents.map(\.session.identity))
    }

    package init(legacy computer: AgentComputer, agents: [AgentRosterAgent]) {
        id = computer.id
        label = computer.label
        nameHelp = computer.nameHelp
        physicalComputerID = nil
        platform = computer.platform
        legacyIssuer = id == "unknown" ? nil : id
        lastSeen = computer.lastVerifiedContact
        self.agents = AgentRosterAgent.ordered(agents)
    }

    private static func physicalID(_ id: String, source: String?) -> String? {
        guard source == "reported", let uuid = UUID(uuidString: id), uuid.uuidString.lowercased() == id,
              id != "00000000-0000-0000-0000-000000000000" else { return nil }
        return id
    }

    func legacyVisible(active: Set<OpaqueID>, includeQuiet: Bool) -> Self? {
        var copy = self
        let agents = agents.map { $0.marked(active: active.contains($0.session.identity)) }
        copy.agents = AgentRosterAgent.ordered(agents.filter { includeQuiet || $0.active })
        return copy.agents.isEmpty ? nil : copy
    }
}

package struct AgentProjectIdentity: Sendable {
    package let id: String
    package let name: String
    package var identity: OpaqueID { id.opaqueID }

    package init(id: String, name: String) {
        self.id = id
        self.name = name
    }

    package init(_ row: WatchValue) throws {
        id = try row["project_id"].string ?? row.requiredText("id")
        name = try row["project_name"].string ?? row.requiredText("name")
        guard !id.isEmpty, !name.isEmpty else { throw ClientError.invalidResponse }
    }
}

package struct AgentRosterProject: Sendable {
    package let project: AgentProjectIdentity
    package let computers: [AgentRosterComputer]

    package var id: String { project.id }
    package var name: String { project.name }
    package var identity: OpaqueID { project.identity }

    package init(project: AgentProjectIdentity, computers: [AgentRosterComputer]) {
        self.project = project
        self.computers = computers.sorted { agentOrder($0.label, $0.id, $1.label, $1.id) }
    }

    package init(_ row: WatchValue) throws {
        let project = try AgentProjectIdentity(row)
        let computers = try row.requireArray("computers").map { try AgentRosterComputer($0, project: project.id) }
        try ensureDistinctAgents(computers.map(\.identity))
        try ensureDistinctAgents(computers.flatMap { $0.agents.map(\.session.identity) })
        self.init(project: project, computers: computers.filter { !$0.agents.isEmpty })
    }
}

package struct AgentSessionOverview: Sendable {
    package let agent: AgentRosterAgent
    package let computer: AgentRosterComputer
    package let projects: [AgentProjectIdentity]
    package let received: AgentPage<AgentMessage>

    package init(_ row: WatchValue, session: String, project: String) throws {
        agent = try AgentRosterAgent(row, project: project)
        guard agent.session.identity == session.opaqueID else { throw ClientError.invalidResponse }
        computer = try AgentRosterComputer(row["computer"], project: nil)
        projects = try row.requireArray("projects").map(AgentProjectIdentity.init)
        guard projects.count == 1, projects[0].identity == project.opaqueID else { throw ClientError.invalidResponse }
        received = try AgentMessage.page(row["received"], session: session, project: project)
    }

    package init(agent: AgentRosterAgent, computer: AgentRosterComputer, project: AgentProjectIdentity,
         received: AgentPage<AgentMessage>) {
        self.agent = agent
        self.computer = computer
        projects = [project]
        self.received = received
    }
}

package enum AgentWireTime {
    package static func date(_ value: String?) -> Date? {
        guard let value else { return nil }
        return try? Date.ISO8601FormatStyle(includingFractionalSeconds: value.contains(".")).parse(value)
    }
}

package func agentOrder(_ name: String, _ id: String, _ otherName: String, _ otherID: String) -> Bool {
    let order = name.localizedStandardCompare(otherName)
    return order == .orderedSame ? id.utf8.lexicographicallyPrecedes(otherID.utf8) : order == .orderedAscending
}

package func ensureDistinctAgents(_ ids: [OpaqueID]) throws {
    guard Set(ids).count == ids.count else { throw ClientError.invalidResponse }
}
