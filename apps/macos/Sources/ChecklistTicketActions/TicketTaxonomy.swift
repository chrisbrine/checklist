import ChecklistOwner
import ChecklistTransport
import Foundation

package struct TicketChoice: Identifiable, Sendable, Equatable {
    package let record: WatchValue

    package init?(_ record: WatchValue, project: String) {
        guard record["project_id"].string.opaqueID == project.opaqueID, record["id"].textValue != nil else { return nil }
        self.record = record
    }

    package var selector: String { record["id"].string ?? "" }
    package var id: OpaqueID { selector.opaqueID }
    package var name: String { record.text("name", "label", "title", "key") ?? selector }
    package var category: String { record["category"].string ?? "" }
    package var retired: Bool { record["retired"].bool == true }
    package var canceled: Bool { ["canceled", "cancelled"].contains(category) }
    package var directlySelectable: Bool {
        !retired && !category.isEmpty && !["active", "review", "done", "completed"].contains(category)
    }

    package static func readTaxonomy(_ id: WatchID, using client: ChecklistClient, key: String) async throws -> [Self] {
        let value = try await client.ownerRead(ticketProjectPath(id) + ["taxonomy"], project: id.project)
        return try value.requireArray(key).compactMap { Self($0, project: id.project) }
    }
}

package struct TicketWorker: Codable, Sendable, Equatable, Identifiable {
    package let selector: String
    package let provider: String
    package let label: String
    package let authorization: String

    package var id: OpaqueID { selector.opaqueID }

    package init?(_ row: WatchValue, project: String, providers: Set<String>) {
        guard row["project_id"].string.opaqueID == project.opaqueID,
              row["state"].string == "active",
              let provider = row["provider"].string, providers.contains(provider),
              let selector = row["id"].textValue, let authorization = row["authorization_generation"].textValue else {
            return nil
        }
        self.selector = selector
        self.provider = provider
        label = row.text("label") ?? selector
        self.authorization = authorization
    }

    package func matches(_ other: Self) -> Bool {
        id == other.id && provider == other.provider && authorization == other.authorization
    }

    package var value: WatchValue { .object(["kind": .string("agent"), "session_id": .string(selector), "provider": .string(provider)]) }
}

package struct TicketWorkers: Sendable {
    package let policy: Int64
    package let rows: [TicketWorker]

    package static func read(_ id: WatchID, using client: ChecklistClient) async throws -> Self {
        let base = ticketProjectPath(id)
        async let policy = client.ownerRead(
            base + ["policy"], project: id.project, arguments: [.init(name: "task_id", value: id.id)]
        )
        async let sessions = client.ownerRead(base + ["sessions"], project: id.project)
        return try await Self(policy: policy, sessions: sessions, project: id.project)
    }

    package init(policy: WatchValue, sessions: WatchValue, project: String) throws {
        self.policy = try policy.requiredRevision()
        let effective = policy["policy"]
        let rules = effective["roles"]["implementer"]["providers"].array.compactMap(\.string)
        let allowed = effective["allowed_providers"].array.compactMap(\.string)
        let supported = Set(["codex", "claude", "gemini", "t3"]).intersection(rules).intersection(allowed)
        rows = try sessions.requireArray("sessions").compactMap {
            TicketWorker($0, project: project, providers: supported)
        }
    }
}
