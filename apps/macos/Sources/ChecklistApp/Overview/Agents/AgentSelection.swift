import ChecklistWatchCore
import ChecklistTransport
import Foundation

package struct AgentCoverage: Hashable, Sendable {
    package let project: String?
    package let generation: String?
    package var visibleGrants: [OpaqueID: String] = [:]
    package var projectNames: [OpaqueID: String] = [:]

    package init(project: String?, generation: String?, visibleGrants: [OpaqueID: String] = [:],
                 projectNames: [OpaqueID: String] = [:]) {
        self.project = project
        self.generation = generation
        self.visibleGrants = visibleGrants
        self.projectNames = projectNames
    }

    package static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.project.opaqueID == rhs.project.opaqueID && lhs.generation == rhs.generation &&
            lhs.visibleGrants == rhs.visibleGrants && lhs.projectNames == rhs.projectNames
    }

    package func hash(into hasher: inout Hasher) {
        hasher.combine(project.opaqueID)
        hasher.combine(generation)
        hasher.combine(visibleGrants)
        hasher.combine(projectNames)
    }

    package var projectIDs: [String] {
        if let project { return [project] }
        return visibleGrants.keys.map(\.rawValue).sorted { $0.utf8.lexicographicallyPrecedes($1.utf8) }
    }

    package func grant(_ id: String) -> String? {
        let value = project.opaqueID == id.opaqueID ? generation : visibleGrants[id.opaqueID]
        return value.flatMap { $0.isEmpty ? nil : $0 }
    }

    package func covers(_ id: String) -> Bool {
        if let project { return project.opaqueID == id.opaqueID }
        return visibleGrants[id.opaqueID] != nil
    }

    package func excluding(_ revoked: Set<OpaqueID>) -> Self {
        var result = self
        result.visibleGrants = visibleGrants.filter { !revoked.contains($0.key) }
        result.projectNames = projectNames.filter { !revoked.contains($0.key) }
        return result
    }
}

package struct AgentSelection: Equatable, Sendable {
    package let project: AgentProjectIdentity
    package let computer: AgentRosterComputer
    package let agent: AgentRosterAgent

    package init(project: AgentProjectIdentity, computer: AgentRosterComputer, agent: AgentRosterAgent) {
        self.project = project
        self.computer = computer
        self.agent = agent
    }

    package var projectID: String { project.id }
    package var sessionID: String { agent.session.id }
    package var session: AgentSession { agent.session }

    package static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.project.identity == rhs.project.identity && lhs.session.identity == rhs.session.identity
    }
}

package struct AgentPaging<Row: Sendable>: Sendable {
    package var page: AgentPage<Row>?
    package var back: [String?] = []
    package var cursor: String?

    package init() {}

    package mutating func set(_ page: AgentPage<Row>, move: AgentPageMove, cursor requested: String?) {
        switch move {
        case .first: back = []
        case .previous: _ = back.popLast()
        case .next: back.append(cursor)
        }
        cursor = requested
        self.page = page
    }

    package func request(_ move: AgentPageMove) -> String? {
        switch move {
        case .first: nil
        case .next: page?.next
        case .previous: back.last ?? nil
        }
    }

    package mutating func fetch(_ move: AgentPageMove, read: @Sendable (String?) async throws -> AgentPage<Row>) async throws {
        let cursor = request(move)
        do {
            let page = try await read(cursor)
            set(page, move: move, cursor: cursor)
        } catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            let page = try await read(nil)
            set(page, move: .first, cursor: nil)
        }
    }
}

package enum AgentPageMove { case first, next, previous }
