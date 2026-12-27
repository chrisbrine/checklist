import ChecklistOwner
import ChecklistTransport
import Foundation

package struct DetailHistoryRecord: Identifiable {
    package let id: OpaqueID
    package let value: WatchValue
    package let target: NoteSubject

    package init?(_ value: WatchValue, within subject: NoteSubject) {
        guard let id = value["id"].string, !id.isEmpty,
              value["project_id"].string.opaqueID == subject.id.project.opaqueID else { return nil }
        self.id = id.opaqueID
        self.value = value
        switch subject {
        case .ticket(let ticket):
            guard value["task_id"].string.opaqueID == ticket.id.opaqueID else { return nil }
            target = subject
        case .triage(let triage):
            guard value["triage_id"].string.opaqueID == triage.id.opaqueID else { return nil }
            target = value["task_id"].string.map { .ticket(WatchID(triage.project, $0)) } ?? subject
        }
    }

    package var canRequestCorrection: Bool {
        value["origin"].string == "human_ui" && value["author_session_id"].string == "human" &&
            value["kind"].string == "note" && value["correction_of"] == .null &&
            value["note_revision_state"].string != "retracted" && value["protected_notice"].bool != true
    }

    package static func scoped(_ rows: [WatchValue], to subject: NoteSubject) -> [Self] {
        var seen = Set<OpaqueID>()
        return rows.compactMap { row in
            guard let record = Self(row, within: subject), seen.insert(record.id).inserted else { return nil }
            return record
        }
    }
}

struct DetailDeliverySnapshot {
    let rows: [WatchValue]
    let savedForPickup: Bool
    let timeline: [WatchValue]

    init(_ value: WatchValue, subject: NoteSubject, message: OpaqueID) throws {
        guard value["message_id"].string.opaqueID == message,
              value[subject.detailSelector].string.opaqueID == subject.id.id.opaqueID else {
            throw ClientError.invalidResponse
        }
        rows = try value.requireArray("deliveries")
        guard rows.allSatisfy({ $0["message_id"].string.opaqueID == message }) else {
            throw ClientError.invalidResponse
        }
        savedForPickup = rows.isEmpty && value["delivery_status"].string == "saved_for_pickup"
        timeline = value["timeline"].array
    }

    static func read(_ client: ChecklistClient, subject: NoteSubject, message: OpaqueID) async throws -> Self {
        let project = subject.id.project
        let path = ["v1", "projects", project, "messages", message.rawValue, "deliveries"]
        let value = try await client.ownerRead(path, project: project,
                                               arguments: [.init(name: subject.detailSelector, value: subject.id.id)])
        return try Self(value, subject: subject, message: message)
    }
}

extension NoteSubject {
    var detailSelector: String {
        switch self {
        case .ticket: "task_id"
        case .triage: "triage_id"
        }
    }
}
