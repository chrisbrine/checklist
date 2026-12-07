import ChecklistOwner
import ChecklistTransport
import Foundation

struct TicketArchivePreview: Equatable, Sendable {
    let revision: TicketRevision
    let id: String
    let cleanBytes: Int64
    let retainedBytes: Int64
    let heldBytes: Int64
    let holdReasons: [String]

    init(_ value: WatchValue, revision: TicketRevision) throws {
        guard value["project_id"].string.opaqueID == revision.project.opaqueID,
              value["task_id"].string.opaqueID == revision.task.opaqueID,
              value["task_revision"].integer == revision.version,
              let id = value["cleanup_preview_id"].textValue, UUID(uuidString: id) != nil,
              let clean = value["clean_bytes"].integer, clean >= 0,
              let retained = value["retained_bytes"].integer, retained >= 0,
              let held = value["held_bytes"].integer, held >= 0 else {
            throw TicketActionIssue.invalidPreview
        }
        self.revision = revision
        self.id = id
        cleanBytes = clean
        retainedBytes = retained
        heldBytes = held
        holdReasons = Set(value["holds"].array.flatMap { $0["reasons"].array.compactMap(\.string) }).sorted()
    }

    func confirmation(clean: Bool) throws -> TicketMutation {
        guard !clean || cleanBytes > 0 else { throw TicketActionIssue.invalidPreview }
        return TicketMutation(method: .archive, form: .other, revision: revision, fields: [
            "action": .string("archive"), "cleanup": .boolean(clean), "cleanup_preview_id": .string(id),
        ])
    }
}
