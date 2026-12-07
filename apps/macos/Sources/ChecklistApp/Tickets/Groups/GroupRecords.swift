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

struct GroupRecord: Sendable {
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

struct GroupRevision: Codable, Equatable, Sendable {
    let kind: ChecklistGroupKind
    let resourceID: String
    let revision: Int64
}

struct GroupDetailRefresh: Equatable {
    let id: WatchID
    let revision: Int64?
    let invalidation: UUID?
}

struct GroupTicket: Identifiable, Sendable {
    let id: WatchID
    let revision: Int64
    let value: WatchValue

    init(id: WatchID, value: WatchValue) throws {
        guard !id.project.isEmpty, !id.id.isEmpty,
              value["id"].string.opaqueID == id.id.opaqueID,
              value["project_id"].string.opaqueID == id.project.opaqueID else {
            throw ClientError.invalidResponse
        }
        self.id = id
        revision = try value.requiredRevision()
        self.value = value
    }

    init(_ row: WatchRow) throws { try self.init(id: row.id, value: row.value) }

    var title: String { value.text("title", "key") ?? id.id }
    var key: String { value.text("key") ?? id.id }
    var epic: WatchID? { value.text("epic_id").map { WatchID(id.project, $0) } }

    var label: String { "\(key) · \(title)" }
}
