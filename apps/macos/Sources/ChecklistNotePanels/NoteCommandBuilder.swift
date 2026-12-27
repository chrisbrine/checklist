import ChecklistOwner
import ChecklistTransport
import Foundation

/// Inputs needed to build one signed `message_send` command matching Native and `note-cases.json`.
package struct NoteCommandSpec: Sendable {
    package let body: String
    package let routing: NoteStripRouting
    package let mentionTarget: String?
    package let attachments: [NoteAttachmentItem]

    package init(
        body: String,
        routing: NoteStripRouting = .init(),
        mentionTarget: String? = nil,
        attachments: [NoteAttachmentItem] = []
    ) {
        self.body = body
        self.routing = routing
        self.mentionTarget = mentionTarget
        self.attachments = attachments
    }
}

/// Pure argument builder and `OwnerAction` factory shared by the native strip and parity tests.
/// Re-reads `owner_note_destination` right before signing so a changed receiver stops the send.
package enum NoteCommandBuilder {
    package static func projectSelector(_ projectID: String) -> String {
        "p1_" + Data(projectID.utf8).map { String(format: "%02x", $0) }.joined()
    }

    package static func composedBody(body: String, attachments: [NoteAttachmentItem]) -> String {
        guard !attachments.isEmpty else { return body }
        return ([body] + attachments.map(\.fallback)).joined(separator: "\n\n")
    }

    package static func companionContent(body: String, attachments: [NoteAttachmentItem]) -> WatchValue? {
        guard !attachments.isEmpty else { return nil }
        let lead: WatchValue = .object(["block_id": .string("text"), "type": .string("markdown"), "fallback": .string(body)])
        let media = attachments.enumerated().map { $0.element.block(index: $0.offset + 1) }
        return .object(["schema_version": .integer(1), "blocks": .array([lead] + media)])
    }

    package static func buildFields(destination: NoteDestination, spec: NoteCommandSpec) throws -> [String: WatchValue] {
        let fullBody = composedBody(body: spec.body, attachments: spec.attachments)
        guard !spec.body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              fullBody.utf8.count <= 16_000 else { throw ClientError.invalidRequest }
        try spec.routing.validate()
        try validateExtras(destination: destination, spec: spec)
        let field = NoteDestination.subjectField(destination.subject)
        var fields: [String: WatchValue] = [
            field: .string(destination.subject.id.id),
            "body": .string(fullBody),
            "kind": .string(spec.routing.kind),
        ]
        try applyRouting(&fields, destination: destination, routing: spec.routing)
        if let content = companionContent(body: spec.body, attachments: spec.attachments) {
            fields["content"] = content
        }
        if let mention = spec.mentionTarget { fields["mention_target"] = .string(mention) }
        return fields
    }

    package static func buildAction(
        destination: NoteDestination,
        spec: NoteCommandSpec,
        subjectKey: String,
        client: ChecklistClient,
        restoringTriageDraft: Bool = false
    ) throws -> OwnerAction {
        let fields = try buildFields(destination: destination, spec: spec)
        let expectedSubject = destination.subject
        let expectedToken = destination.token.opaqueID
        // A restored native Triage draft carries only the signed destination token.
        // An empty list on a fresh send is still an explicit recipient snapshot.
        let expectedRecipients: [NoteRecipient]?
        if case .triage = expectedSubject, restoringTriageDraft, destination.recipients.isEmpty {
            expectedRecipients = nil
        } else {
            expectedRecipients = destination.recipients
        }
        let expectedAttachments = spec.attachments
        return try OwnerAction("message_send", project: expectedSubject.id.project, subject: subjectKey, fields: fields) {
            let current = try await NoteDestination.read(client, subject: expectedSubject)
            guard current.token.opaqueID == expectedToken,
                  expectedRecipients == nil || current.recipients == expectedRecipients else {
                throw WatchIssue.changed
            }
            try await verifyAttachments(expectedAttachments, subject: expectedSubject, using: client)
        }
    }

    package static func verifyAttachments(
        _ attachments: [NoteAttachmentItem],
        subject: NoteSubject,
        using client: ChecklistClient
    ) async throws {
        guard !attachments.isEmpty else { return }
        guard case .ticket(let ticket) = subject else { throw ClientError.invalidRequest }
        for item in attachments {
            let row = try await client.ownerQuery(
                "attachment_read",
                project: ticket.project,
                fields: ["attachment_id": item.attachmentID]
            )
            guard row["id"].string.opaqueID == item.attachmentID.opaqueID,
                  row["project_id"].string.opaqueID == ticket.project.opaqueID,
                  row["task_id"].string.opaqueID == ticket.id.opaqueID,
                  row["mode"].string == "managed",
                  row["availability"].string == "available",
                  row["unlinked"].bool == false,
                  row["sha256"].string == item.digest else {
                throw WatchIssue.changed
            }
        }
    }

    package static func prepareMentionsAction(
        destination: NoteDestination,
        body: String,
        selections: [WatchValue] = [],
        client: ChecklistClient
    ) throws -> OwnerAction {
        guard case .ticket(let ticket) = destination.subject,
              !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              body.utf8.count <= 16_000 else { throw ClientError.invalidRequest }
        let expectedSubject = destination.subject
        let expectedToken = destination.token.opaqueID
        let expectedRecipients = destination.recipients
        return try OwnerAction(
            "message_mentions_prepare",
            project: ticket.project,
            subject: ticket.id,
            fields: [
                "task_id": .string(ticket.id),
                "body": .string(body),
                "selections": .array(selections),
            ]
        ) {
            let current = try await NoteDestination.read(client, subject: expectedSubject)
            guard current.token.opaqueID == expectedToken, current.recipients == expectedRecipients else {
                throw WatchIssue.changed
            }
        }
    }

    private static func validateExtras(destination: NoteDestination, spec: NoteCommandSpec) throws {
        try validateAttachments(destination: destination, spec: spec)
        try validateMention(destination: destination, spec: spec)
    }

    private static func validateAttachments(destination: NoteDestination, spec: NoteCommandSpec) throws {
        guard !spec.attachments.isEmpty else { return }
        guard case .ticket = destination.subject,
              spec.attachments.count <= NoteAttachmentItem.maxPerNote,
              Set(spec.attachments.map(\.attachmentID)).count == spec.attachments.count,
              spec.routing.correctionOf == nil, !spec.routing.retraction else { throw ClientError.invalidRequest }
    }

    private static func validateMention(destination: NoteDestination, spec: NoteCommandSpec) throws {
        guard let mention = spec.mentionTarget else { return }
        guard !mention.isEmpty, case .ticket = destination.subject,
              spec.routing.exactSessionID == nil, spec.routing.audience == nil,
              !spec.routing.direction, spec.routing.correctionOf == nil else { throw WatchIssue.changed }
    }

    private static func applyRouting(
        _ fields: inout [String: WatchValue],
        destination: NoteDestination,
        routing: NoteStripRouting
    ) throws {
        if let exactID = routing.exactSessionID {
            guard case .ticket = destination.subject,
                  let recipient = destination.recipients.first(where: { $0.id == exactID.opaqueID }) else {
                throw WatchIssue.changed
            }
            fields["recipient"] = .object(["kind": .string("session"), "session_id": .string(recipient.sessionID)])
            fields["expected_recipient_generation"] = .string(recipient.generation)
        } else {
            fields["expected_destination"] = .string(destination.token)
        }
        if let audience = routing.audience { fields["audience"] = .string(audience) }
        if routing.direction { fields["requires_action"] = .boolean(true) }
        if let correction = routing.correctionOf { fields["correction_of"] = .string(correction) }
    }
}
