import ChecklistOwner
import ChecklistTransport
import Foundation

/// Re-read the prior note under this exact subject before a correction and
/// carry the current destination digest into the owner's signed command.
struct DetailNoteDestination: Sendable {
    let digest: String
    let recipients: [String]

    static func read(_ subject: NoteSubject, using client: ChecklistClient) async throws -> Self {
        let id = subject.id
        let base = ["v1", "projects", id.project]
        let view: WatchValue
        switch subject {
        case .ticket:
            view = try await client.ownerRead(base + ["tickets", id.id, "context"], project: id.project)
        case .triage:
            view = try await client.ownerRead(base + ["triages"], project: id.project,
                                              arguments: [.init(name: "triage_id", value: id.id)])
        }
        let result = view["owner_note_destination"]
        guard result["writable"].bool == true, result["project_id"].string.opaqueID == id.project.opaqueID,
              result[subject.detailSelector].string.opaqueID == id.id.opaqueID else { throw WatchIssue.changed }
        let digest = try result.requiredText("token")
        let recipients = try result.requireArray("recipients").map { try $0.requiredText("display") }
        return Self(digest: digest, recipients: recipients)
    }

    var description: String {
        recipients.isEmpty ? "No current recipient. The note is saved for pickup." : recipients.joined(separator: ", ")
    }
}

struct DetailNoteCorrection: Codable, Sendable {
    var kind = Kind.correction
    var body: String
    var destination = ""

    enum Kind: String, CaseIterable, Codable, Sendable {
        case correction, retraction

        var title: String { self == .correction ? "Correct" : "Retract" }
    }

    var valid: Bool { !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && body.utf8.count <= 16_000 }

    func ownerAction(on subject: NoteSubject, message: OpaqueID, using client: ChecklistClient) throws -> OwnerAction {
        guard valid, !destination.isEmpty else { throw ClientError.invalidRequest }
        let id = subject.id
        return try OwnerAction("message_send", project: id.project,
                               subject: Self.journal(subject, message: message).form, fields: [
            subject.detailSelector: .string(id.id), "correction_of": .string(message.rawValue),
            "kind": .string(kind.rawValue), "body": .string(body), "expected_destination": .string(destination),
        ]) {
            _ = try await DetailDeliverySnapshot.read(client, subject: subject, message: message)
            let current = try await DetailNoteDestination.read(subject, using: client)
            guard current.digest.opaqueID == destination.opaqueID else { throw WatchIssue.changed }
        }
    }

    static func journal(_ subject: NoteSubject, message: OpaqueID) -> DraftScope {
        let identity = [subject.detailSelector, subject.id.id, message.rawValue]
        let framed = identity.map { "\($0.utf8.count):\($0)" }.joined()
        return .init(projectID: subject.id.project, form: "detail-note-correction:" + Data(framed.utf8).ownerDigest)
    }
}
