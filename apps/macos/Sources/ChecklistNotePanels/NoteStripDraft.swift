import ChecklistOwner
import ChecklistTransport
import Foundation

/// Durable note strip draft persisted in the app's local vault across reloads, drops, and restarts.
package struct NoteStripDraft: Codable, Equatable, Sendable {
    package var body = ""
    package var routing = NoteStripRouting()
    package var destinationToken = ""
    package var attachments: [NoteAttachmentItem] = []
    package var mentionTarget: String?
    package var mentionBodyDigest: String?

    package init(
        body: String = "",
        routing: NoteStripRouting = .init(),
        destinationToken: String = "",
        attachments: [NoteAttachmentItem] = []
    ) {
        self.body = body
        self.routing = routing
        self.destinationToken = destinationToken
        self.attachments = attachments
    }

    package var isValid: Bool {
        let full = NoteCommandBuilder.composedBody(body: body, attachments: attachments)
        return !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && full.utf8.count <= 16_000
    }

    package var requiresConfirmation: Bool {
        routing.requiresConfirmation || mentionTarget != nil
    }

    package var activeMentionTarget: String? {
        guard let mentionTarget, let mentionBodyDigest else { return nil }
        let full = NoteCommandBuilder.composedBody(body: body, attachments: attachments)
        return Data(full.utf8).ownerDigest == mentionBodyDigest ? mentionTarget : nil
    }

    package static func journal(for subject: NoteSubject) -> DraftScope {
        let digest = Data(subject.id.id.utf8).ownerDigest
        let prefix = switch subject {
        case .ticket: "strip-note:task:"
        case .triage: "detail-triage-note:"
        }
        return DraftScope(projectID: subject.id.project, form: prefix + digest)
    }

    package static func read(_ client: ChecklistClient, subject: NoteSubject) async throws -> Self? {
        guard let bytes = try await client.draft(for: journal(for: subject)) else { return nil }
        return try JSONDecoder().decode(Self.self, from: bytes)
    }

    package func save(_ client: ChecklistClient, subject: NoteSubject) async throws {
        let data = try JSONEncoder().encode(self)
        try await client.saveDraft(data, target: Self.journal(for: subject))
    }

    package func commandSpec() -> NoteCommandSpec {
        NoteCommandSpec(body: body, routing: routing, mentionTarget: activeMentionTarget, attachments: attachments)
    }
}

/// Receipt or uncertain/refusal feedback shown in the bottom strip.
package enum NoteStripOutcome: Equatable, Sendable {
    case none
    case saved(message: String, canUndo: Bool)
    case uncertain(commandID: String)
    case refused(String)
}
