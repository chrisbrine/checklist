import ChecklistTransport
import Foundation

public enum NoteSubject: Hashable, Sendable {
    case ticket(WatchID)
    case triage(WatchID)

    public var id: WatchID {
        switch self { case .ticket(let id), .triage(let id): id }
    }

    var field: String {
        switch self { case .ticket: "task_id"; case .triage: "triage_id" }
    }
}

struct OwnerNoteDestination: Sendable {
    struct Recipient: Equatable, Sendable {
        let id: String
        let generation: String
        let name: String
        let role: String
        var identity: OpaqueID { id.opaqueID }

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.identity == rhs.identity && lhs.generation == rhs.generation && lhs.name == rhs.name && lhs.role == rhs.role
        }

        init(_ value: WatchValue) throws {
            id = try value.requiredText("session_id")
            generation = try value.requiredText("authorization_generation")
            guard let number = UInt64(generation), number > 0, String(number) == generation else {
                throw ClientError.invalidResponse
            }
            name = try value.requiredText("display")
            role = try value.requiredText("role")
        }
    }

    let subject: NoteSubject
    let token: String
    let recipients: [Recipient]

    static func read(_ client: ChecklistClient, subject: NoteSubject) async throws -> Self {
        let id = subject.id
        let base = ["v1", "projects", id.project]
        let result: WatchValue
        switch subject {
        case .ticket:
            result = try await client.ownerRead(base + ["tickets", id.id, "context"], project: id.project)
        case .triage:
            result = try await client.ownerRead(base + ["triages"], project: id.project,
                                                arguments: [.init(name: "triage_id", value: id.id)])
        }
        let destination = result["owner_note_destination"]
        guard destination["project_id"].string.opaqueID == id.project.opaqueID, destination[subject.field].string.opaqueID == id.id.opaqueID,
              destination["writable"].bool == true else { throw WatchIssue.changed }
        let recipients = try destination.requireArray("recipients").map(Recipient.init)
        guard Set(recipients.map(\.identity)).count == recipients.count else { throw ClientError.invalidResponse }
        return try Self(subject: subject, token: destination.requiredText("token"), recipients: recipients)
    }

    struct Routing {
        var audience: String?
        var exact: Recipient?
        var direction = false
        var correction: String?
        var retraction = false

        var kind: String { correction == nil ? "note" : (retraction ? "retraction" : "correction") }

        func validate() throws {
            guard audience.map({ ["holder", "orchestrator"].contains($0) }) != false,
                  !direction || (exact == nil && audience == nil && correction == nil),
                  correction == nil || (exact == nil && audience == nil),
                  exact == nil || audience == nil,
                  !retraction || correction != nil else { throw ClientError.invalidRequest }
        }
    }

    func action(
        body: String, routing: Routing = .init(), mentions: OwnerNoteMentions? = nil, client: ChecklistClient,
        companion: OwnerNoteCompanion? = nil
    ) throws -> OwnerAction {
        let id = subject.id
        guard !body.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, body.utf8.count <= 16_000 else {
            throw ClientError.invalidRequest
        }
        try routing.validate()
        try validateCompanion(companion, body: body, routing: routing)
        var fields = try routedFields(body: body, routing: routing)
        fields["content"] = companion?.content
        fields["mention_target"] = try mentionToken(mentions, body: body, routing: routing).map(WatchValue.string)
        return try OwnerAction("message_send", project: id.project, subject: subject.field + ":" + id.id, fields: fields) {
            let current = try await Self.read(client, subject: subject)
            guard current.token.opaqueID == token.opaqueID, current.recipients == recipients else { throw WatchIssue.changed }
            if let companion { try await companion.verify(subject: subject, using: client) }
        }
    }

    private func validateCompanion(_ companion: OwnerNoteCompanion?, body: String, routing: Routing) throws {
        if let companion {
            guard companion.body == body, routing.correction == nil, !routing.retraction else { throw ClientError.invalidRequest }
        }
    }

    private func routedFields(body: String, routing: Routing) throws -> [String: WatchValue] {
        var fields: [String: WatchValue] = [
            subject.field: .string(subject.id.id), "body": .string(body), "kind": .string(routing.kind),
        ]
        if let exact = routing.exact {
            guard recipients.contains(exact), subject.field == "task_id" else { throw WatchIssue.changed }
            fields["recipient"] = .object(["kind": .string("session"), "session_id": .string(exact.id)])
            fields["expected_recipient_generation"] = .string(exact.generation)
        } else {
            fields["expected_destination"] = .string(token)
        }
        if let audience = routing.audience { fields["audience"] = .string(audience) }
        if routing.direction { fields["requires_action"] = .boolean(true) }
        if let correction = routing.correction { fields["correction_of"] = .string(correction) }
        return fields
    }

    private func mentionToken(_ mentions: OwnerNoteMentions?, body: String, routing: Routing) throws -> String? {
        guard let mentions else { return nil }
        guard subject.field == "task_id", routing.exact == nil, routing.audience == nil,
              !routing.direction, routing.correction == nil, mentions.subject == subject,
              mentions.bodyDigest == Data(body.utf8).ownerDigest, mentions.resolved else { throw WatchIssue.changed }
        return mentions.token
    }

    func prepareMentions(body: String, selections: [WatchValue], client: ChecklistClient) throws -> OwnerAction {
        guard subject.field == "task_id", !body.isEmpty, body.utf8.count <= 16_000 else {
            throw ClientError.invalidRequest
        }
        return try OwnerAction("message_mentions_prepare", project: subject.id.project, subject: subject.id.id,
                               fields: ["task_id": .string(subject.id.id), "body": .string(body),
                                        "selections": .array(selections)]) {
            let current = try await Self.read(client, subject: subject)
            guard current.token.opaqueID == token.opaqueID, current.recipients == recipients else { throw WatchIssue.changed }
        }
    }
}

struct OwnerNoteMentions {
    struct Choice: Identifiable {
        let id: Int
        let title: String
        let target: WatchValue
    }

    struct Mention: Identifiable {
        let id: Int64
        let end: Int64
        let title: String
        let choices: [Choice]

        func selection(_ index: Int?) -> WatchValue? {
            guard let index, choices.indices.contains(index) else { return nil }
            return .object(["start": .integer(id), "end": .integer(end), "target": choices[index].target])
        }
    }

    let subject: NoteSubject
    let bodyDigest: String
    let token: String?
    let resolved: Bool
    let matches: [Mention]
    let resolvedNames: [String]

    init(_ data: WatchValue, subject: NoteSubject, body: String) throws {
        self.subject = subject
        bodyDigest = Data(body.utf8).ownerDigest
        let tokens = try data.requireArray("tokens")
        guard data["body_sha256"].string == bodyDigest, data["parser"].string == "ordinary-mentions-1",
              tokens.count <= 50 else { throw ClientError.invalidResponse }
        token = data["mention_target"].string
        let state = data["state"].string
        resolved = state == "prepared" || state == "untagged"
        try Self.validate(state: state, token: token, hasTokens: !tokens.isEmpty)
        let bytes = Array(body.utf8)
        var lastEnd: Int64 = 0
        var parsed: [Mention] = []
        var names: [String] = []
        for row in tokens {
            guard let start = row["start"].integer, let end = row["end"].integer, start >= lastEnd,
                  end > start, end <= bytes.count,
                  String(bytes: bytes[Int(start)..<Int(end)], encoding: .utf8) != nil else {
                throw ClientError.invalidResponse
            }
            lastEnd = end
            let choices = try Self.choices(in: row, for: subject)
            switch row["state"].string {
            case "resolved":
                guard let match = choices.first(where: { $0.target == row["target"] }) else {
                    throw ClientError.invalidResponse
                }
                names.append(match.title)
            case "ambiguous" where !resolved && choices.count > 1,
                 "not_found" where !resolved && choices.isEmpty:
                parsed.append(try Mention(id: start, end: end, title: row.requiredText("query"), choices: choices))
            default: throw ClientError.invalidResponse
            }
        }
        guard resolved || !parsed.isEmpty else { throw ClientError.invalidResponse }
        matches = parsed
        resolvedNames = names
    }

    private static func validate(state: String?, token: String?, hasTokens: Bool) throws {
        switch state {
        case "prepared" where token?.isEmpty == false: break
        case "untagged" where token == nil && !hasTokens: break
        case "needs_selection" where token == nil && hasTokens: break
        default: throw ClientError.invalidResponse
        }
    }

    private static func choices(in row: WatchValue, for subject: NoteSubject) throws -> [Choice] {
        let candidates = try row.requireArray("candidates")
        return try candidates.enumerated().map { index, choice in
            let target = choice["target"]
            guard choice["project_id"].string.opaqueID == subject.id.project.opaqueID else { throw WatchIssue.changed }
            let id: String
            switch target["kind"].string {
            case "ticket" where Set(target.fields.keys) == ["kind", "task_id"]:
                id = try target.requiredText("task_id")
            case "session" where Set(target.fields.keys) == ["kind", "session_id", "authorization_generation"]:
                id = try target.requiredText("session_id")
                _ = try target.requiredText("authorization_generation")
            default: throw ClientError.invalidResponse
            }
            return Choice(id: index, title: (choice.text("label", "key") ?? id) + " · " + id, target: target)
        }
    }
}

struct OwnerDelivery: Identifiable, Sendable {
    let id: OpaqueID
    let name: String
    let state: String

    static func rows(_ data: WatchValue) -> [Self] {
        let actual = data["continuation_deliveries"] == .null ? data["deliveries"] : data["continuation_deliveries"]
        let omissions = data["continuation_deliveries"] == .null ? data["delivery_omissions"].array : []
        return (actual.array + omissions).enumerated().compactMap { index, row in
            guard let session = row["recipient_session_id"].string, let state = row["state"].string else { return nil }
            return Self(id: (row["id"].string ?? session + ":" + String(index)).opaqueID,
                        name: row.text("recipient_display", "label") ?? session, state: state)
        }
    }

    var title: String {
        switch state {
        case "saved_for_pickup", "pickup_pending": "Saved for pickup"
        case "queued", "pending": "Queued"
        case "acknowledged": "Acknowledged"
        case "not_delivered_binding_stale": "Delivery unavailable"
        default: label(state)
        }
    }
}
