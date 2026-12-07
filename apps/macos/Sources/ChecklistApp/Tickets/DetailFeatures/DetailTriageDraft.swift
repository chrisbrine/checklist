import ChecklistOwner
import ChecklistTransport
import Foundation

struct DetailTriageDraft: Codable, Equatable, Sendable {
    var body = ""
    var destination = ""

    var valid: Bool { !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && body.utf8.count <= 16_000 }

    static func journal(_ id: WatchID) -> DraftScope {
        .init(projectID: id.project, form: "detail-triage-note:" + Data(id.id.utf8).ownerDigest)
    }

    func action(_ id: WatchID, client: ChecklistClient) throws -> OwnerAction {
        guard valid, !destination.isEmpty else { throw ClientError.invalidRequest }
        return try OwnerAction("message_send", project: id.project, subject: Self.journal(id).form, fields: [
            "triage_id": .string(id.id), "body": .string(body), "kind": .string("note"),
            "expected_destination": .string(destination),
        ]) {
            let current = try await DetailNoteDestination.read(.triage(id), using: client)
            guard current.digest.opaqueID == destination.opaqueID else { throw WatchIssue.changed }
        }
    }
}
