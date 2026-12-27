import ChecklistOwner
import ChecklistTransport
import Foundation

/// Persisted snapshot of the original destination sent with a pending note command,
/// so `checkReceipt()` always reconstructs the exact original intent even after recipients change.
package struct PendingDestinationSnapshot: Codable, Equatable, Sendable {
    package let token: String
    package let recipients: [NoteRecipient]

    package init(token: String, recipients: [NoteRecipient]) {
        self.token = token
        self.recipients = recipients
    }

    package func destination(for subject: NoteSubject) -> NoteDestination {
        NoteDestination(subject: subject, token: token, recipients: recipients)
    }
}

/// Wire-compatible Triage draft format matching Native `DetailTriageDraft` (`{"body","destination"}`)
/// on the shared `detail-triage-note:<digest>` vault journal scope.
private struct TriageVaultDraft: Codable {
    let body: String
    let destination: String
}

/// Durable note strip draft persisted in the app's local vault across reloads, drops, and restarts.
/// Shares wire-compatible `detail-triage-note:<digest>` encoding with Native `DetailTriageDraft`.
package struct NoteStripDraft: Codable, Equatable, Sendable {
    package var body = ""
    package var routing = NoteStripRouting()
    package var destinationToken = ""
    package var attachments: [NoteAttachmentItem] = []
    package var mentionTarget: String?
    package var mentionBodyDigest: String?
    package var pendingDestination: PendingDestinationSnapshot?

    private enum CodingKeys: String, CodingKey {
        case body, routing, destinationToken, destination, attachments, mentionTarget, mentionBodyDigest, pendingDestination
    }

    package init(
        body: String = "",
        routing: NoteStripRouting = .init(),
        destinationToken: String = "",
        attachments: [NoteAttachmentItem] = [],
        pendingDestination: PendingDestinationSnapshot? = nil
    ) {
        self.body = body
        self.routing = routing
        self.destinationToken = destinationToken
        self.attachments = attachments
        self.pendingDestination = pendingDestination
    }

    package init(from decoder: any Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        body = try box.decodeIfPresent(String.self, forKey: .body) ?? ""
        routing = try box.decodeIfPresent(NoteStripRouting.self, forKey: .routing) ?? NoteStripRouting()
        let token = try box.decodeIfPresent(String.self, forKey: .destinationToken)
            ?? box.decodeIfPresent(String.self, forKey: .destination)
            ?? ""
        destinationToken = token
        attachments = try box.decodeIfPresent([NoteAttachmentItem].self, forKey: .attachments) ?? []
        mentionTarget = try box.decodeIfPresent(String.self, forKey: .mentionTarget)
        mentionBodyDigest = try box.decodeIfPresent(String.self, forKey: .mentionBodyDigest)
        pendingDestination = try box.decodeIfPresent(PendingDestinationSnapshot.self, forKey: .pendingDestination)
    }

    package func encode(to encoder: any Encoder) throws {
        var box = encoder.container(keyedBy: CodingKeys.self)
        try box.encode(body, forKey: .body)
        try box.encode(routing, forKey: .routing)
        try box.encode(destinationToken, forKey: .destinationToken)
        try box.encode(attachments, forKey: .attachments)
        try box.encodeIfPresent(mentionTarget, forKey: .mentionTarget)
        try box.encodeIfPresent(mentionBodyDigest, forKey: .mentionBodyDigest)
        try box.encodeIfPresent(pendingDestination, forKey: .pendingDestination)
    }

    package var isValid: Bool {
        let full = NoteCommandBuilder.composedBody(body: body, attachments: attachments)
        return !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && full.utf8.count <= 16_000
    }

    package var requiresConfirmation: Bool {
        routing.requiresConfirmation || activeMentionTarget != nil
    }

    package var activeMentionTarget: String? {
        guard let mentionTarget, let mentionBodyDigest else { return nil }
        let full = NoteCommandBuilder.composedBody(body: body, attachments: attachments)
        return Data(full.utf8).ownerDigest == mentionBodyDigest ? mentionTarget : nil
    }

    package func encode(for subject: NoteSubject) throws -> Data {
        switch subject {
        case .triage:
            try JSONEncoder().encode(TriageVaultDraft(body: body, destination: destinationToken))
        case .ticket:
            try JSONEncoder().encode(self)
        }
    }

    package static func decode(_ bytes: Data) throws -> Self {
        try JSONDecoder().decode(Self.self, from: bytes)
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
        return try decode(bytes)
    }

    package func save(_ client: ChecklistClient, subject: NoteSubject) async throws {
        try await client.saveDraft(encode(for: subject), target: Self.journal(for: subject))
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
