import ChecklistOverview
import ChecklistTransport
import Foundation

package struct AgentReads: LegacyAgentReads {
    package let client: ChecklistClient
    package let windowID: UUID?

    package init(client: ChecklistClient, windowID: UUID? = nil) {
        self.client = client
        self.windowID = windowID
    }

    package func computers(project: String?, cursor: String?, generation: String?) async throws -> AgentPage<AgentComputer> {
        let page = try await read(["v1", "agents"], project: project, cursor: cursor, generation: generation)
        return try AgentPage(page, rows: page.requireArray("items").map(AgentComputer.init))
    }

    package func sessions(machine: String, project: String?, includeEnded: Bool, cursor: String?,
                  generation: String?) async throws -> AgentPage<AgentSession> {
        var arguments = [URLQueryItem(name: "machine_id", value: machine)]
        if includeEnded { arguments.append(.init(name: "include_ended", value: "true")) }
        let page = try await read(["v1", "agents"], project: project, cursor: cursor,
                                  generation: generation, arguments: arguments)
        let rows = try page.requireArray("items").map { try AgentSession($0, machine: machine) }
        return try AgentPage(page, rows: rows.filter { includeEnded || $0.state == "current" })
    }

    package static func receivedPath(_ session: String) -> [String] { ["v1", "agents", session, "received"] }

    package func received(session: String, project: String?, cursor: String?,
                  generation: String?) async throws -> AgentPage<AgentMessage> {
        let page = try await read(Self.receivedPath(session), project: project, cursor: cursor, generation: generation)
        return try AgentMessage.page(page, session: session, project: project)
    }

    package func messageText(session: String, message: AgentMessage.ID, generation: String?) async throws -> String {
        try await client.readPlainText(ProjectionQuery(Self.receivedPath(session), arguments: [
            .init(name: "project_id", value: message.project),
            .init(name: "message_id", value: message.message),
        ], projectID: message.project, scopeGeneration: generation, reusable: false).forWorkspaceReader(windowID))
    }

    package func recipientGeneration(session: String, project: String) async throws -> String {
        let value = try await read(Self.receivedPath(session), project: project, cursor: nil, generation: nil,
                                   options: .recipientGeneration)
        guard let generation = value["send_target"]["recipient_generation"].string,
              let number = UInt64(generation), number > 0, String(number) == generation else {
            throw WatchIssue.changed
        }
        return generation
    }

    private enum ReadOptions {
        case page, recipientGeneration

        var limit: Int { self == .page ? 25 : 1 }
        var reusable: Bool { self == .page }
    }

    private func read(
        _ path: [String], project: String?, cursor: String?, generation: String?,
        arguments: [URLQueryItem] = [], options: ReadOptions = .page
    ) async throws -> WatchValue {
        var args = arguments + [URLQueryItem(name: "limit", value: String(options.limit))]
        if let project { args.append(.init(name: "project_id", value: project)) }
        if let cursor { args.append(.init(name: "cursor", value: cursor)) }
        let response = try await client.read(ProjectionQuery(path, arguments: args, projectID: project,
                                                   scopeGeneration: generation, reusable: options.reusable).forWorkspaceReader(windowID))
        return try response.decode(WatchValue.self)
    }
}
