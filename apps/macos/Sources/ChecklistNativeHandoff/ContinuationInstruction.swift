import ChecklistOwner
import ChecklistTransport
import Foundation

package enum ContinuationProvider: String, CaseIterable, Identifiable, Sendable {
    case codex, claude, gemini

    package var id: Self { self }
    package var title: String {
        switch self {
        case .codex: "Codex"
        case .claude: "Claude"
        case .gemini: "Gemini"
        }
    }
    package var bundleID: String? {
        switch self {
        case .codex: "com.openai.codex"
        case .claude: "com.anthropic.claudefordesktop"
        case .gemini: nil
        }
    }
}

package struct NativeTicketTarget: Equatable, Hashable, Sendable {
    package let ticket: WatchID
    package let revision: Int64
    package let key: OpaqueID

    package init?(id: WatchID, record: WatchValue) {
        let open = ["draft", "ready", "queued", "active", "in_progress", "working", "review", "blocked", "parked"]
        guard Self.matches(id, record), record["archived"].bool != true, record["trashed"].bool != true,
              let category = record["status_category"].string, open.contains(category),
              let revision = try? record.requiredRevision(),
              let key = try? record.requiredText("key"), key.utf8.count <= 320,
              !key.utf8.contains(where: { $0 < 32 || $0 == 127 }) else { return nil }
        ticket = id
        self.revision = revision
        self.key = key.opaqueID
    }

    package static func matches(_ id: WatchID, _ record: WatchValue) -> Bool {
        record["project_id"].string.opaqueID == id.project.opaqueID && record["id"].string.opaqueID == id.id.opaqueID
    }

    package static func read(_ id: WatchID, using client: ChecklistClient) async throws -> WatchValue {
        let page = try await client.ownerRead(["v1", "projects", id.project, "tickets", id.id], project: id.project)
        let ticket = page["task"].fields.isEmpty ? page : page["task"]
        guard matches(id, ticket) else { throw ClientError.invalidResponse }
        return ticket
    }

    package func requireCurrent(_ current: Self?) throws {
        guard current == self else { throw WatchIssue.changed }
    }

    package func instruction(origin: ServerOrigin) throws -> String {
        let identifiers = [ticket.project, ticket.id]
        guard identifiers.allSatisfy({ value in
            !value.isEmpty && value != "." && value != ".." && !value.contains("/") && !value.contains("\\") &&
                !value.contains("%") && !value.utf8.contains { $0 < 32 || $0 == 127 }
        }), var link = URLComponents(string: origin.description) else { throw ClientError.invalidRequest }
        link.path = "/v1/projects/\(ticket.project)/tickets/\(ticket.id)"
        guard let ticketURL = link.url else { throw ClientError.invalidRequest }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let selectors = try encoder.encode(["project_id": ticket.project, "task_id": ticket.id])
        return """
            Use Checklist for ticket \(key.rawValue).
            Ticket link: \(ticketURL.absoluteString)
            Read this exact ticket (`task_context`) and its project rules for this exact `project_id` through Checklist.
            Attach this verified conversation using the Checklist MCP tool `session_attach_task` with these selectors (omit `command_id` on a fresh MCP write so the broker obtains a server-issued ID; if a reply is lost, check `command_status` and reuse the original `command_id` only with these identical selectors):
            \(String(decoding: selectors, as: UTF8.self))
            Attaching links conversation context only: it creates no project, binds no folder (`project_workspace_bind` is separate), and leaves the ticket's claim (`work_claim`) and assignment unchanged.
            """
    }
}
