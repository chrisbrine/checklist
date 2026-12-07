import ChecklistTransport
import Foundation

package struct OwnerNoteAttachment: Identifiable, Hashable, Sendable {
    package static let maxPerNote = 12
    let target: EvidenceTarget
    let digest: String
    let kind: String

    package init?(_ row: WatchValue, ticket: WatchID) {
        guard row["project_id"].string.opaqueID == ticket.project.opaqueID,
              row["task_id"].string.opaqueID == ticket.id.opaqueID,
              row["mode"].string == "managed", row["availability"].string == "available", row["unlinked"].bool == false,
              let target = EvidenceTarget(row, ticket: ticket), let digest = target.sha256,
              EvidenceTarget.isDigest(digest), (1...200).contains(target.attachment.utf8.count) else { return nil }
        self.target = target
        self.digest = digest
        kind = Self.kind(row["mime_type"].string)
    }

    package var id: OpaqueID { target.attachment.opaqueID }
    package var title: String { target.name }

    var fallback: String { "Attachment: " + String(title.prefix(200)).replacingOccurrences(of: "@", with: "＠") }

    func block(_ index: Int) -> WatchValue {
        .object([
            "block_id": .string("attachment-\(index)"), "type": .string("media"), "fallback": .string(fallback),
            "media_kind": .string(kind), "attachment_ref": .object([
                "attachment_id": .string(target.attachment), "sha256": .string(digest), "representation": .string("original"),
            ]),
        ])
    }

    private static func kind(_ mime: String?) -> String {
        if mime == "application/pdf" { return "pdf" }
        let family = mime?.split(separator: "/").first.map(String.init) ?? ""
        return ["image", "text", "video", "audio"].contains(family) ? family : "file"
    }
}

struct OwnerNoteCompanion: Sendable {
    let text: String
    let attachments: [OwnerNoteAttachment]

    var body: String { ([text] + attachments.map(\.fallback)).joined(separator: "\n\n") }

    var content: WatchValue {
        let lead: WatchValue = .object(["block_id": .string("text"), "type": .string("markdown"), "fallback": .string(text)])
        return .object(["schema_version": .integer(1),
                        "blocks": .array([lead] + attachments.enumerated().map { $0.element.block($0.offset + 1) })])
    }

    func verify(subject: NoteSubject, using client: ChecklistClient) async throws {
        guard case let .ticket(ticket) = subject, (1...OwnerNoteAttachment.maxPerNote).contains(attachments.count),
              Set(attachments.map(\.id)).count == attachments.count,
              attachments.allSatisfy({ $0.target.ticket == ticket }) else { throw ClientError.invalidRequest }
        for attachment in attachments {
            _ = try await EvidenceReader(client: client).metadata(attachment.target, representation: .original)
        }
    }
}
