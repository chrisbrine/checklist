import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package enum ChecklistGroupKind: String, Codable, Sendable {
    case epic, triage

    package var title: String { self == .epic ? "Epic" : "Triage" }
    package var endpoint: String { self == .epic ? "epics" : "triages" }
    package var selector: String { rawValue + "_id" }
    package var briefField: String { self == .epic ? "description" : "purpose" }
}

package struct GroupRecord: Sendable {
    package let kind: ChecklistGroupKind
    package let id: WatchID
    package let revision: Int64
    package let value: WatchValue

    package init(kind: ChecklistGroupKind, id: WatchID, value: WatchValue) throws {
        guard !id.project.isEmpty, !id.id.isEmpty, value["id"].string.opaqueID == id.id.opaqueID,
              value["project_id"].string.opaqueID == id.project.opaqueID,
              value["kind"].string == kind.rawValue else { throw ClientError.invalidResponse }
        self.kind = kind
        self.id = id
        revision = try value.requiredRevision()
        self.value = value
    }

    package var revisionBasis: GroupRevision { .init(kind: kind, resourceID: id.id, revision: revision) }
    package var title: String { value.text("name", "key") ?? kind.title }
    package var brief: String { value.text("brief", "description", "purpose") ?? "" }
    package var archived: Bool { value["archived"].bool == true }
    package var orchestrated: Bool { value["orchestration"]["state"].string == "active" }

    package func orderedMemberIDs() throws -> [OpaqueID] {
        let rows = try value.requireArray("task_ids")
        let ids = rows.compactMap { item in
            item.string.flatMap { $0.isEmpty ? nil : $0.opaqueID }
        }
        guard Set(ids).count == rows.count else { throw ClientError.invalidResponse }
        return ids
    }

    package func memberIDs() throws -> Set<OpaqueID> { try Set(orderedMemberIDs()) }
}

package struct GroupRevision: Codable, Equatable, Sendable {
    package let kind: ChecklistGroupKind
    package let resourceID: String
    package let revision: Int64

    package init(kind: ChecklistGroupKind, resourceID: String, revision: Int64) {
        (self.kind, self.resourceID, self.revision) = (kind, resourceID, revision)
    }
}

struct GroupDetailRefresh: Equatable {
    let id: WatchID
    let revision: Int64?
    let invalidation: UUID?
}

package struct GroupTicket: Identifiable, Sendable {
    package let id: WatchID
    package let revision: Int64
    package let value: WatchValue

    package init(id: WatchID, value: WatchValue) throws {
        guard !id.project.isEmpty, !id.id.isEmpty,
              value["id"].string.opaqueID == id.id.opaqueID,
              value["project_id"].string.opaqueID == id.project.opaqueID else {
            throw ClientError.invalidResponse
        }
        self.id = id
        revision = try value.requiredRevision()
        self.value = value
    }

    package init(_ row: WatchRow) throws { try self.init(id: row.id, value: row.value) }

    package var title: String { value.text("title", "key") ?? id.id }
    package var key: String { value.text("key") ?? id.id }
    package var epic: WatchID? { value.text("epic_id").map { WatchID(id.project, $0) } }

    package var label: String { "\(key) · \(title)" }
}
