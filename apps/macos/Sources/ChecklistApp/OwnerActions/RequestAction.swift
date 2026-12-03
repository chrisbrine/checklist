import ChecklistTransport
import Foundation

struct RequestDraft: Codable, Equatable, Sendable {
    var text: [OpaqueID: String] = [:]
    var selections: [OpaqueID: [OpaqueID]] = [:]
    var files: [OpaqueID: [AnswerFile]] = [:]
    var pendingFiles: [AnswerFileUpload.Pending] = []
    var explanation = ""

    func reconciled(from old: OwnerRequest, to current: OwnerRequest) -> Self {
        let unchangedText = current.questions.filter { question in
            question.type == "text" && old.questions.contains(question)
        }
        // Choices, file selections and checks always require a fresh selection.
        return Self(text: text.filter { entry in unchangedText.contains { $0.id.opaqueID == entry.key } },
                    explanation: explanation)
    }
}

extension RequestDraft {
    private struct LegacyKey: CodingKey {
        let stringValue: String
        var intValue: Int? { nil }
        init(stringValue: String) { self.stringValue = stringValue }
        init?(intValue: Int) { return nil }
    }

    init(from decoder: any Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        // Older drafts stored JSON objects. OpaqueID dictionaries encode as key/value pairs.
        func readMap<Value: Decodable>(_ key: CodingKeys) throws -> [OpaqueID: Value] {
            if (try? fields.nestedUnkeyedContainer(forKey: key)) != nil {
                return try fields.decode([OpaqueID: Value].self, forKey: key)
            }
            let legacy = try fields.nestedContainer(keyedBy: LegacyKey.self, forKey: key)
            return try Dictionary(uniqueKeysWithValues: legacy.allKeys.map { ($0.stringValue.opaqueID, try legacy.decode(Value.self, forKey: $0)) })
        }
        text = try readMap(.text)
        selections = try readMap(.selections)
        files = try readMap(.files)
        pendingFiles = try fields.decode([AnswerFileUpload.Pending].self, forKey: .pendingFiles)
        explanation = try fields.decode(String.self, forKey: .explanation)
    }
}

struct AnswerFile: Codable, Equatable, Sendable {
    let objectID: String
    let objectVersion: Int64
    let sha256: String
    let name: String

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.objectID.opaqueID == rhs.objectID.opaqueID && lhs.objectVersion == rhs.objectVersion &&
            lhs.sha256 == rhs.sha256 && lhs.name == rhs.name
    }

    var wire: WatchValue {
        .object(["object_id": .string(objectID), "object_version": .integer(objectVersion), "sha256": .string(sha256)])
    }
}

struct RequestQuestion: Equatable, Sendable {
    struct Option: Equatable, Sendable {
        let id: String
        let title: String

        static func == (lhs: Self, rhs: Self) -> Bool { lhs.id.opaqueID == rhs.id.opaqueID && lhs.title == rhs.title }
    }

    let id: String
    let prompt: String
    let type: String
    let required: Bool
    let multiple: Bool
    let custom: Bool
    let options: [Option]

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.id.opaqueID == rhs.id.opaqueID && lhs.prompt == rhs.prompt && lhs.type == rhs.type &&
            lhs.required == rhs.required && lhs.multiple == rhs.multiple && lhs.custom == rhs.custom &&
            lhs.options == rhs.options
    }

    init(_ row: WatchValue) throws {
        id = try row.requiredText("id")
        prompt = try row.requiredText("prompt")
        type = try row.requiredText("type")
        required = row["required"].bool ?? true
        multiple = row["multiple"].bool == true
        custom = row["allow_custom"].bool == true
        let offered = try row["options"].array.map {
            try Option(id: $0.requiredText("id"), title: $0.text("label", "title", "text") ?? $0.requiredText("id"))
        }
        switch type {
        case "text", "choice": options = offered
        case "approval":
            options = Self.results([("approved", "Approve"), ("changes_requested", "Changes requested"),
                                    ("declined", "Decline"), ("not_checked", "Not checked")], offered: offered)
        case "check":
            options = Self.results([("passed", "Pass"), ("failed", "Fail"),
                                    ("declined", "Decline"), ("not_checked", "Not checked")], offered: offered)
        default: throw ClientError.invalidResponse
        }
        guard Set(options.map(\.id.opaqueID)).count == options.count else { throw ClientError.invalidResponse }
    }

    private static func results(_ choices: [(String, String)], offered: [Option]) -> [Option] {
        choices.filter { choice in offered.isEmpty || offered.contains { $0.id.opaqueID == choice.0.opaqueID } }
            .map { Option(id: $0.0, title: $0.1) }
    }

    func answer(_ draft: RequestDraft) throws -> WatchValue? {
        let text = (draft.text[id.opaqueID] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let selected = draft.selections[id.opaqueID] ?? []
        guard text.utf8.count <= 16_000, Set(selected).count == selected.count,
              Set(selected).isSubset(of: Set(options.map(\.id.opaqueID))) else { throw ClientError.invalidRequest }
        var fields: [String: WatchValue] = ["question_id": .string(id)]
        switch type {
        case "text":
            guard !text.isEmpty else { return nil }
            fields["text"] = .string(text)
        case "choice":
            guard !text.isEmpty || !selected.isEmpty else { return nil }
            guard text.isEmpty || custom else { throw ClientError.invalidRequest }
            guard selected.count + (text.isEmpty ? 0 : 1) <= (multiple ? 100 : 1) else {
                throw ClientError.invalidRequest
            }
            fields["option_ids"] = .array(selected.map(\.rawValue).sorted {
                $0.utf8.lexicographicallyPrecedes($1.utf8)
            }.map(WatchValue.string))
            if !text.isEmpty { fields["custom_text"] = .string(text) }
        default:
            guard let result = selected.first else { return nil }
            guard selected.count == 1 else { throw ClientError.invalidRequest }
            fields["result"] = .string(result.rawValue)
        }
        return .object(fields)
    }
}

struct RequestFileQuestion: Equatable, Sendable {
    let id: String
    let prompt: String
    let kind: String
    let multiple: Bool
    let required: Bool

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.id.opaqueID == rhs.id.opaqueID && lhs.prompt == rhs.prompt && lhs.kind == rhs.kind &&
            lhs.multiple == rhs.multiple && lhs.required == rhs.required
    }

    init(_ row: WatchValue) throws {
        id = try row.requiredText("id")
        prompt = try row.requiredText("prompt")
        kind = row.text("kind", "selection") ?? "file"
        guard ["file", "directory", "either"].contains(kind) else { throw ClientError.invalidResponse }
        multiple = row["multiple"].bool == true
        required = row["required"].bool ?? true
    }
}

enum RequestResponse: String, CaseIterable, Sendable {
    case answer, partial, clarification, cannotDo = "cannot_do", snooze, unsnooze, cancel

    var title: String {
        switch self {
        case .answer: "Send answer"
        case .partial: "Send partial answer"
        case .clarification: "Ask for clarification"
        case .cannotDo: "Cannot do"
        case .snooze: "Snooze"
        case .unsnooze: "Unsnooze"
        case .cancel: "Cancel request"
        }
    }
}

struct OwnerRequest: Sendable {
    let entry: InboxEntry
    let record: WatchValue
    let review: WatchValue
    let questions: [RequestQuestion]
    let fileQuestions: [RequestFileQuestion]
    let allowed: [RequestResponse]
    let evidence: [EvidenceTarget]
    let draftScope: DraftScope
    let fence: WatchValue

    static func read(_ client: ChecklistClient, entry: InboxEntry) async throws -> Self {
        let project = try entry.requiredProject()
        let base = ["v1", "projects", project]
        let id = entry.id.kind == .review ? try entry.record.requiredText("request_id") : entry.id.id
        let response = try await client.ownerRead(base + ["requests", id], project: project)
        let request = response["request"] == .null ? response : response["request"]
        guard request["id"].string.opaqueID == id.opaqueID, request["project_id"].string.opaqueID == project.opaqueID,
              entry.taskID == nil || entry.taskID.opaqueID == request["task_id"].string.opaqueID else { throw WatchIssue.changed }
        let review: WatchValue
        if let reviewID = request["review_request_id"].string {
            guard entry.id.kind != .review || entry.id.id.opaqueID == reviewID.opaqueID else { throw WatchIssue.changed }
            review = try await client.ownerRead(base + ["review-requests", reviewID, "context"], project: project)
        } else {
            guard entry.id.kind != .review else { throw WatchIssue.changed }
            review = .null
        }
        return try Self(entry: entry, request: request, review: review)
    }

    init(entry: InboxEntry, request: WatchValue, review: WatchValue) throws {
        self.entry = entry
        self.record = request
        self.review = review
        let id = try request.requiredText("id")
        let revision = try request.requiredRevision()
        let formRevision = try request.requiredRevision("form_revision")
        let formIdentity = try request.requiredText("form_identity")
        let project = try entry.requiredProject()
        let spec = request["spec"] == .null ? request : request["spec"]
        questions = try spec.requireArray("questions").map(RequestQuestion.init)
        fileQuestions = try spec["file_requests"].array.map(RequestFileQuestion.init)
        guard Set(questions.map(\.id.opaqueID)).count == questions.count,
              Set(fileQuestions.map(\.id.opaqueID)).count == fileQuestions.count else { throw ClientError.invalidResponse }
        let options = try request.requireArray("owner_actions")
        allowed = try options.map {
            guard let action = $0.string.flatMap(RequestResponse.init) else { throw ClientError.invalidResponse }
            return action
        }
        if entry.status == .answered && !allowed.isEmpty { throw WatchIssue.changed }

        var fields: [String: WatchValue] = ["request_id": .string(id), "expected_revision": .integer(revision),
                                           "form_revision": .integer(formRevision), "form_identity": .string(formIdentity)]
        let ticket = request["task_id"].string.map { WatchID(project, $0) }
        let exactEvidence = try Self.exactEvidence(request, review: review, ticket: ticket, project: project, fields: &fields)
        evidence = try exactEvidence.map {
            guard let ticket, let target = EvidenceTarget($0, ticket: ticket, reference: true),
                  target.revision != nil, target.objectVersion != nil else { throw ClientError.invalidResponse }
            return target
        }
        fence = .object(fields)
        // Only the form and immutable review/attachment targets identify the draft.
        // Partial replies advance the request revision without replacing that form.
        let identity: [WatchValue] = [
            .string(id), .integer(formRevision), .string(formIdentity), fields["review_request_id"] ?? .null,
            fields["target_manifest_id"] ?? .null, fields["target_manifest_sha256"] ?? .null,
            .array(exactEvidence.map { .object($0.ownerFields(["attachment_id", "artifact_id", "sha256",
                                                             "attachment_revision", "object_version"])) }),
        ]
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        draftScope = .init(projectID: project, form: "request:" + (try encoder.encode(identity)).ownerDigest)
    }

    private static func exactEvidence(
        _ request: WatchValue, review: WatchValue, ticket: WatchID?, project: String,
        fields: inout [String: WatchValue]
    ) throws -> [WatchValue] {
        var exactEvidence = request["inspection_targets"].array
        if let reviewID = request["review_request_id"].string {
            exactEvidence += try reviewEvidence(reviewID, request: request, review: review, ticket: ticket, project: project, fields: &fields)
        }
        if let attachment = request["target_attachment_id"].string {
            let digest = try request.requiredText("target_sha256")
            guard EvidenceTarget.isDigest(digest), exactEvidence.contains(where: {
                ($0["attachment_id"].string ?? $0["artifact_id"].string).opaqueID == attachment.opaqueID &&
                    $0["sha256"].string == digest
            }) else { throw WatchIssue.changed }
            fields["target_attachment_id"] = .string(attachment)
            fields["target_sha256"] = .string(digest)
        }
        return exactEvidence
    }

    private static func reviewEvidence(
        _ reviewID: String, request: WatchValue, review: WatchValue, ticket: WatchID?, project: String,
        fields: inout [String: WatchValue]
    ) throws -> [WatchValue] {
        guard let ticket, review["task"]["id"].string.opaqueID == ticket.id.opaqueID,
              review["task"]["project_id"].string.opaqueID == project.opaqueID,
              review["review_request"]["id"].string.opaqueID == reviewID.opaqueID,
              let target = request["target_manifest_id"].string,
              review["target_manifest"]["id"].string.opaqueID == target.opaqueID,
              review["review_request"]["target_manifest_id"].string.opaqueID == target.opaqueID,
              let digest = review["target_manifest"]["sha256"].string, EvidenceTarget.isDigest(digest)
        else { throw WatchIssue.changed }
        fields["review_request_id"] = .string(reviewID)
        fields["expected_review_request_revision"] = .integer(try review["review_request"].requiredRevision())
        fields["target_manifest_id"] = .string(target)
        fields["target_manifest_sha256"] = .string(digest)
        fields["expected_task_revision"] = .integer(try review["task"].requiredRevision())
        fields["direction_cursor"] = .string(try review.requiredText("direction_cursor"))
        return review["inspection_targets"].array
    }

    var title: String { record.text("title") ?? entry.title }
    var instructions: String? { record.text("instructions", "body", "description") }
    var requesterSession: String? { record["requester_session_id"].string }

    func consume(_ result: OwnerResult, using client: ChecklistClient) async throws -> Bool {
        guard case .committed(let id, let data) = result else { return false }
        let response = data["request"] == .null ? data : data["request"]
        let remove = response["id"].string.opaqueID == record["id"].string.opaqueID &&
            ["answered", "canceled", "cancelled"].contains(response["state"].string ?? "")
        try await client.retireFeature(draftScope, commandID: id, removeDraft: remove)
        return remove
    }

    func action(_ response: RequestResponse, draft: RequestDraft, inspected: Set<EvidenceTarget>,
                client: ChecklistClient) throws -> OwnerAction {
        guard allowed.contains(response) else { throw ClientError.invalidRequest }
        var fields = fence.fields
        let method: String
        switch response {
        case .snooze, .unsnooze:
            method = "human_request_snooze"
            fields["snoozed"] = .boolean(response == .snooze)
        case .cancel:
            method = "human_request_cancel"
        case .answer, .partial, .clarification, .cannotDo:
            method = "human_request_answer"
            try addResponse(response, draft: draft, inspected: inspected, fields: &fields)
        }
        return try OwnerAction(method, project: entry.id.project, subject: record.requiredText("id"), fields: fields) {
            let current = try await Self.read(client, entry: entry)
            guard current.fence == fence, current.questions == questions, current.fileQuestions == fileQuestions,
                  current.allowed.contains(response), current.evidence == evidence else { throw WatchIssue.changed }
        }
    }

    private func addResponse(
        _ response: RequestResponse, draft: RequestDraft, inspected: Set<EvidenceTarget>,
        fields: inout [String: WatchValue]
    ) throws {
        let explanation = draft.explanation.trimmingCharacters(in: .whitespacesAndNewlines)
        guard explanation.utf8.count <= 16_000 else { throw ClientError.invalidRequest }
        let answers = try questions.compactMap { try $0.answer(draft) }
        let incomplete = answers.contains { $0["result"].string == "not_checked" }
        if incomplete || response == .clarification || response == .cannotDo {
            guard !explanation.isEmpty else { throw ClientError.invalidRequest }
        }
        let files: [WatchValue] = try fileQuestions.compactMap { item in
            guard let selected = draft.files[item.id.opaqueID], !selected.isEmpty else { return nil }
            guard item.kind != "directory", selected.count <= (item.multiple ? 100 : 1),
                  Set(selected.map(\.objectID.opaqueID)).count == selected.count else { throw ClientError.invalidRequest }
            return .object(["file_request_id": .string(item.id), "object_refs": .array(selected.map(\.wire))])
        }
        if response == .answer {
            try requireCompleteAnswer(answers: answers, files: files, incomplete: incomplete, inspected: inspected, fields: &fields)
        }
        if response == .partial {
            guard !answers.isEmpty || !files.isEmpty || !explanation.isEmpty else { throw ClientError.invalidRequest }
            fields["partial"] = .boolean(true)
        }
        fields["response"] = .string([.answer, .partial].contains(response) ? "answered" : response.rawValue)
        fields["answers"] = .array(answers)
        fields["files"] = .array(files)
        fields["explanation"] = .string(explanation)
    }

    private func requireCompleteAnswer(
        answers: [WatchValue], files: [WatchValue], incomplete: Bool, inspected: Set<EvidenceTarget>,
        fields: inout [String: WatchValue]
    ) throws {
        guard questions.filter(\.required).allSatisfy({ question in
            answers.contains { $0["question_id"].string.opaqueID == question.id.opaqueID }
        }), fileQuestions.filter(\.required).allSatisfy({ file in
            files.contains { $0["file_request_id"].string.opaqueID == file.id.opaqueID }
        }) else { throw ClientError.invalidRequest }
        if !incomplete {
            guard Set(evidence).isSubset(of: inspected) else { throw WatchIssue.changed }
            fields["inspected_evidence"] = try .array(evidence.map { target in
                guard let digest = target.sha256, let version = target.objectVersion else {
                    throw ClientError.invalidResponse
                }
                return .object(["attachment_id": .string(target.attachment), "sha256": .string(digest),
                                "object_version": .integer(version)])
            })
        }
    }
}
