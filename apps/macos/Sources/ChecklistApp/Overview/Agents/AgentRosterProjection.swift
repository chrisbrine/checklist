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
}

package struct AgentRosterAgent: Sendable {
    package let session: AgentSession
    package let statedRole: AgentStatedRole?
    package let work: [AgentWorkItem]

    package init(_ row: WatchValue, project: String) throws {
        session = try AgentSession(roster: row)
        statedRole = try AgentStatedRole(row["stated_role"])
        work = try row.requireArray("work").compactMap { try AgentWorkItem($0, project: project) }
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
    package var identity: OpaqueID { id.opaqueID }

    package init(_ row: WatchValue) throws {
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
    }

    private static func physicalID(_ id: String, source: String?) -> String? {
        guard source == "reported", let uuid = UUID(uuidString: id), uuid.uuidString.lowercased() == id,
              id != "00000000-0000-0000-0000-000000000000" else { return nil }
        return id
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

package struct AgentSessionOverview: Sendable {
    package let agent: AgentRosterAgent
    package let computer: AgentRosterComputer
    package let projects: [AgentProjectIdentity]
    package let received: AgentPage<AgentMessage>

    package init(_ row: WatchValue, session: String, project: String) throws {
        agent = try AgentRosterAgent(row, project: project)
        guard agent.session.identity == session.opaqueID else { throw ClientError.invalidResponse }
        computer = try AgentRosterComputer(row["computer"])
        projects = try row.requireArray("projects").map(AgentProjectIdentity.init)
        guard projects.count == 1, projects[0].identity == project.opaqueID else { throw ClientError.invalidResponse }
        received = try AgentMessage.page(row["received"], session: session, project: project)
    }
}

package enum AgentWireTime {
    package static func date(_ value: String?) -> Date? {
        guard let value else { return nil }
        return try? Date.ISO8601FormatStyle(includingFractionalSeconds: value.contains(".")).parse(value)
    }
}

package func ensureDistinctAgents(_ ids: [OpaqueID]) throws {
    guard Set(ids).count == ids.count else { throw ClientError.invalidResponse }
}
