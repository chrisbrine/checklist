import ChecklistOwner
import ChecklistTicketPanels
import ChecklistTransport
import Foundation

/// One verified recipient returned by `owner_note_destination` for a ticket or Triage.
package struct NoteRecipient: Codable, Equatable, Identifiable, Sendable {
    package let sessionID: String
    package let generation: String
    package let display: String
    package let role: String

    package var id: OpaqueID { sessionID.opaqueID }

    package init(sessionID: String, generation: String, display: String, role: String) {
        self.sessionID = sessionID
        self.generation = generation
        self.display = TicketPanelText.plain(display)
        self.role = role
    }

    package init(_ value: WatchValue) throws {
        sessionID = try value.requiredText("session_id")
        generation = try value.requiredText("authorization_generation")
        guard let number = UInt64(generation), number > 0, String(number) == generation else {
            throw ClientError.invalidResponse
        }
        display = TicketPanelText.plain(try value.requiredText("display"))
        role = try value.requiredText("role")
    }

    package static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.id == rhs.id && lhs.generation == rhs.generation && lhs.display == rhs.display && lhs.role == rhs.role
    }
}

/// Routing choices for a native note strip send. Non-default options require explicit confirmation.
package struct NoteStripRouting: Codable, Equatable, Sendable {
    package var audience: String?
    package var exactSessionID: String?
    package var direction = false
    package var correctionOf: String?
    package var retraction = false

    package init(
        audience: String? = nil,
        exactSessionID: String? = nil,
        direction: Bool = false,
        correctionOf: String? = nil,
        retraction: Bool = false
    ) {
        self.audience = audience
        self.exactSessionID = exactSessionID
        self.direction = direction
        self.correctionOf = correctionOf
        self.retraction = retraction
    }

    package var kind: String { correctionOf == nil ? "note" : (retraction ? "retraction" : "correction") }

    package var requiresConfirmation: Bool {
        audience != nil || exactSessionID != nil || direction || correctionOf != nil || retraction
    }

    package func validate() throws {
        if let audience, !["holder", "orchestrator"].contains(audience) { throw ClientError.invalidRequest }
        if exactSessionID != nil && audience != nil { throw ClientError.invalidRequest }
        if retraction && correctionOf == nil { throw ClientError.invalidRequest }
        try validateExclusiveFlags()
    }

    private func validateExclusiveFlags() throws {
        if direction && (exactSessionID != nil || audience != nil || correctionOf != nil) {
            throw ClientError.invalidRequest
        }
        if correctionOf != nil && (exactSessionID != nil || audience != nil) {
            throw ClientError.invalidRequest
        }
    }
}

/// Companion managed attachment reference embedded in a rich owner note.
package struct NoteAttachmentItem: Codable, Equatable, Identifiable, Sendable {
    package static let maxPerNote = 12
    package let attachmentID: String
    package let name: String
    package let digest: String
    package let kind: String

    package var id: String { attachmentID }

    package init(attachmentID: String, name: String, digest: String, kind: String) {
        self.attachmentID = attachmentID
        self.name = name
        self.digest = digest
        self.kind = kind
    }

    package var fallback: String {
        "Attachment: " + String(name.prefix(200)).replacingOccurrences(of: "@", with: "＠")
    }

    package func block(index: Int) -> WatchValue {
        .object([
            "block_id": .string("attachment-\(index)"),
            "type": .string("media"),
            "fallback": .string(fallback),
            "media_kind": .string(kind),
            "attachment_ref": .object([
                "attachment_id": .string(attachmentID),
                "sha256": .string(digest),
                "representation": .string("original"),
            ]),
        ])
    }
}

/// Snapshot of who will receive a note and the server's destination token bound into the signature.
package struct NoteDestination: Equatable, Sendable {
    package let subject: NoteSubject
    package let token: String
    package let recipients: [NoteRecipient]

    package init(subject: NoteSubject, token: String, recipients: [NoteRecipient]) {
        self.subject = subject
        self.token = token
        self.recipients = recipients
    }

    package static func read(_ client: ChecklistClient, subject: NoteSubject) async throws -> Self {
        let id = subject.id
        let base = ["v1", "projects", id.project]
        let reply: WatchValue = switch subject {
        case .ticket:
            try await client.ownerRead(base + ["tickets", id.id, "context"], project: id.project)
        case .triage:
            try await client.ownerRead(base + ["triages"], project: id.project,
                                       arguments: [.init(name: "triage_id", value: id.id)])
        }
        let dest = reply["owner_note_destination"]
        let field = subjectField(subject)
        guard dest["project_id"].string.opaqueID == id.project.opaqueID,
              dest[field].string.opaqueID == id.id.opaqueID,
              dest["writable"].bool == true else { throw WatchIssue.changed }
        let rows = try dest.requireArray("recipients").map(NoteRecipient.init)
        guard Set(rows.map(\.id)).count == rows.count else { throw ClientError.invalidResponse }
        return try Self(subject: subject, token: dest.requiredText("token"), recipients: rows)
    }

    package func filteredRecipients(for routing: NoteStripRouting) -> [NoteRecipient] {
        if routing.direction || routing.correctionOf != nil { return recipients }
        if let exact = routing.exactSessionID { return recipients.filter { $0.id == exact.opaqueID } }
        if routing.audience == "holder" {
            return recipients.filter { ["holder", "handler", "registered_child"].contains($0.role) }
        }
        if routing.audience == "orchestrator" { return recipients.filter { $0.role == "triage_orchestrator" } }
        return recipients
    }

    package func summary(for routing: NoteStripRouting) -> String {
        let names = filteredRecipients(for: routing).map { TicketPanelText.plain($0.display) }
        guard !names.isEmpty else { return "Saved for pickup when a handler is available." }
        if names.count == 1 { return "To \(names[0])" }
        let head = names.dropLast().joined(separator: ", ")
        return "To \(head) and \(names.last ?? "")"
    }

    package static func subjectField(_ subject: NoteSubject) -> String {
        switch subject {
        case .ticket: "task_id"
        case .triage: "triage_id"
        }
    }
}
