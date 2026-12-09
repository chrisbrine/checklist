import ChecklistOwner
import ChecklistTransport
import Foundation

struct TicketChoice: Identifiable, Sendable, Equatable {
    let record: WatchValue

    init?(_ record: WatchValue, project: String) {
        guard record["project_id"].string.opaqueID == project.opaqueID, record["id"].textValue != nil else { return nil }
        self.record = record
    }

    var selector: String { record["id"].string ?? "" }
    var id: OpaqueID { selector.opaqueID }
    var name: String { record.text("name", "label", "title", "key") ?? selector }
    var category: String { record["category"].string ?? "" }
    var retired: Bool { record["retired"].bool == true }
    var canceled: Bool { ["canceled", "cancelled"].contains(category) }
    var directlySelectable: Bool {
        !retired && !category.isEmpty && !["active", "review", "done", "completed"].contains(category)
    }

    static func readTaxonomy(_ id: WatchID, using client: ChecklistClient, key: String) async throws -> [Self] {
        let value = try await client.ownerRead(ticketProjectPath(id) + ["taxonomy"], project: id.project)
        return try value.requireArray(key).compactMap { Self($0, project: id.project) }
    }
}

struct TicketWorker: Codable, Sendable, Equatable, Identifiable {
    let selector: String
    let provider: String
    let label: String
    let authorization: String

    var id: OpaqueID { selector.opaqueID }

    init?(_ row: WatchValue, project: String, providers: Set<String>) {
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

    func matches(_ other: Self) -> Bool {
        id == other.id && provider == other.provider && authorization == other.authorization
    }

    var value: WatchValue { .object(["kind": .string("agent"), "session_id": .string(selector), "provider": .string(provider)]) }
}

struct TicketWorkers: Sendable {
    let policy: Int64
    let rows: [TicketWorker]

    static func read(_ id: WatchID, using client: ChecklistClient) async throws -> Self {
        let base = ticketProjectPath(id)
        async let policy = client.ownerRead(
            base + ["policy"], project: id.project, arguments: [.init(name: "task_id", value: id.id)]
        )
        async let sessions = client.ownerRead(base + ["sessions"], project: id.project)
        return try await Self(policy: policy, sessions: sessions, project: id.project)
    }

    init(policy: WatchValue, sessions: WatchValue, project: String) throws {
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
