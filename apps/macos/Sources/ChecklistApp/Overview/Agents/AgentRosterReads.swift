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

    package func overview(_ selection: AgentSelection, coverage: AgentCoverage) async throws -> AgentSessionOverview {
        let project = selection.projectID
        let session = selection.sessionID
        let generation = coverage.grant(project)
        let query = ProjectionQuery(["v1", "agents", session, "overview"],
                                    arguments: [.init(name: "project_id", value: project)],
                                    projectID: project, scopeGeneration: generation)
        let data = try await client.read(query.forWorkspaceReader(windowID)).decode(WatchValue.self)
        return try AgentSessionOverview(data, session: session, project: project)
    }
}

package protocol LegacyAgentReads: Sendable {
    var client: ChecklistClient { get }
    var windowID: UUID? { get }

    func computers(project: String?, cursor: String?, generation: String?) async throws -> AgentPage<AgentComputer>
    func sessions(machine: String, project: String?, includeEnded: Bool, cursor: String?,
                  generation: String?) async throws -> AgentPage<AgentSession>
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
