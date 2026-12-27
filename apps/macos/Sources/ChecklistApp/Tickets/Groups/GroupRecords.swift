import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package enum ChecklistGroupKind: String, Codable, Sendable {
    case epic, triage

    var title: String { self == .epic ? "Epic" : "Triage" }
    var endpoint: String { self == .epic ? "epics" : "triages" }
    var selector: String { rawValue + "_id" }
    var briefField: String { self == .epic ? "description" : "purpose" }
}

package struct GroupRecord: Sendable {
    let kind: ChecklistGroupKind
    let id: WatchID
    let revision: Int64
    let value: WatchValue

    init(kind: ChecklistGroupKind, id: WatchID, value: WatchValue) throws {
        guard !id.project.isEmpty, !id.id.isEmpty, value["id"].string.opaqueID == id.id.opaqueID,
              value["project_id"].string.opaqueID == id.project.opaqueID,
              value["kind"].string == kind.rawValue else { throw ClientError.invalidResponse }
        self.kind = kind
        self.id = id
        revision = try value.requiredRevision()
        self.value = value
    }

    var revisionBasis: GroupRevision { .init(kind: kind, resourceID: id.id, revision: revision) }
    var title: String { value.text("name", "key") ?? kind.title }
    var brief: String { value.text("brief", "description", "purpose") ?? "" }
    var archived: Bool { value["archived"].bool == true }
    var orchestrated: Bool { value["orchestration"]["state"].string == "active" }

    func orderedMemberIDs() throws -> [OpaqueID] {
        let rows = try value.requireArray("task_ids")
        let ids = rows.compactMap { item in
            item.string.flatMap { $0.isEmpty ? nil : $0.opaqueID }
        }
        guard Set(ids).count == rows.count else { throw ClientError.invalidResponse }
        return ids
    }

    func memberIDs() throws -> Set<OpaqueID> { try Set(orderedMemberIDs()) }
}

package struct GroupRevision: Codable, Equatable, Sendable {
    let kind: ChecklistGroupKind
    let resourceID: String
    let revision: Int64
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
