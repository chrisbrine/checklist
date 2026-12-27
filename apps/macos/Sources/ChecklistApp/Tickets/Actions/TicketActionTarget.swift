import ChecklistOwner
import ChecklistTransport
import Foundation

public struct TicketActionTarget: Sendable {
    public let id: WatchID
    public let record: WatchValue
    public let relations: WatchValue

    public init(id: WatchID, record: WatchValue, relations: WatchValue = .null) {
        self.id = id
        self.record = record
        self.relations = relations
    }

    package var revision: TicketRevision? { try? TicketRevision(id: id, record: record) }
    package var category: String { record["status_category"].string ?? "" }
    package var closed: Bool { ["done", "completed", "canceled", "cancelled"].contains(category) }
    package var superseded: Bool { record["disposition"] == .string("superseded") }
    package var archived: Bool { record["archived"].bool == true }
    package var trashed: Bool { record["trashed"].bool == true }
    package var purged: Bool { record["purged"].bool == true }
    package var locked: Bool {
        record["active_attempt_id"].textValue != nil || record["active_verification_request_id"].textValue != nil
    }
    package var canonical: WatchID? {
        guard superseded, let canonical = record["canonical_task_id"].textValue else { return nil }
        let result = WatchID(id.project, canonical)
        return result == id ? nil : result
    }

    package var unavailable: String? {
        if purged { return "This ticket was permanently removed." }
        if trashed { return "This ticket is in Trash." }
        if revision == nil { return "The ticket revision is unavailable." }
        return nil
    }
}

package struct TicketRevision: Codable, Equatable, Sendable {
    package let project: String
    package let task: String
    package let version: Int64

    package init(id: WatchID, record: WatchValue) throws {
        guard record["project_id"].string.opaqueID == id.project.opaqueID,
              record["id"].string.opaqueID == id.id.opaqueID,
              !id.project.isEmpty, !id.id.isEmpty, record["purged"].bool != true else {
            throw ClientError.invalidResponse
        }
        project = id.project
        task = id.id
        version = try record.requiredRevision()
    }

    package var id: WatchID { WatchID(project, task) }

    package static func == (lhs: Self, rhs: Self) -> Bool { lhs.id == rhs.id && lhs.version == rhs.version }

    package static func fetch(_ id: WatchID, using client: ChecklistClient) async throws -> TicketActionTarget {
        let result = try await client.ownerRead(ticketProjectPath(id) + ["tickets", id.id], project: id.project)
        let record = result["task"].fields.isEmpty ? result : result["task"]
        _ = try TicketRevision(id: id, record: record)
        return TicketActionTarget(id: id, record: record)
    }
}

func ticketProjectPath(_ id: WatchID) -> [String] { ["v1", "projects", id.project] }

extension WatchValue {
    var textValue: String? { string.flatMap { $0.isEmpty ? nil : $0 } }
}

package enum TicketActionIssue: LocalizedError {
    case stale, invalidDraft, revisionRequired, reasonRequired, invalidPreview, unavailableSelection, actionLocked

    package var errorDescription: String? {
        switch self {
        case .stale: "The ticket or connection changed. Reload the current ticket and review the draft."
        case .invalidDraft: "Check the title, brief, acceptance items and tags."
        case .revisionRequired: "Load the ticket’s current revision before making a change."
        case .reasonRequired: "Enter a reason within the shown limit."
        case .invalidPreview: "File-retention information changed. Request a fresh preview."
        case .unavailableSelection: "The selected status, tag, worker or ticket is no longer available."
        case .actionLocked: "Release or resolve the current work before making this change."
        }
    }

    package static func message(_ error: any Error) -> String {
        if let issue = error as? Self { return issue.errorDescription ?? "Could not change the ticket." }
        switch error {
        case ClientError.refused(_, "REVISION_CONFLICT"), ClientError.stale: return Self.stale.localizedDescription
        case ClientError.refused(_, "CLAIM_CONFLICT"), ClientError.refused(_, "SOURCE_EXECUTION_ACTIVE"):
            return Self.actionLocked.localizedDescription
        case ClientError.refused(_, "UNDO_UNAVAILABLE"): return "Original files were already cleaned. You can still unarchive the ticket."
        case ClientError.refused(_, "RELATION_EXISTS"): return "This relation already exists."
        case ClientError.refused(_, "RELATION_CYCLE"): return "This relation would create a cycle."
        case ClientError.refused(_, let code): return code.map { "The server refused this change (" + $0 + ")." }
            ?? "The server refused this change."
        default: return WatchIssue(error).title
        }
    }
}
