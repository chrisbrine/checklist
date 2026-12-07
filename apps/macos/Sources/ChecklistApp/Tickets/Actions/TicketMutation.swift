import ChecklistOwner
import ChecklistTransport
import Foundation

enum TicketActionForm: String, Codable, CaseIterable, Sendable {
    case edit, assignment, preview, other

    func scope(_ id: WatchID) -> DraftScope {
        DraftScope(projectID: id.project, form: "ticket-" + rawValue + ":" + id.id)
    }
}

enum TicketMutationMethod: String, Codable, Sendable {
    case edit = "task_edit"
    case transition = "task_transition"
    case archive = "task_archive"
    case preview = "attachment_cleanup_preview"
    case relation = "task_link"
}

enum TicketMutationBasis: Codable, Equatable, Sendable {
    case none
    case status(String, category: String)
    case tags([String])
    case worker(TicketWorker, policy: Int64)
    case ticket(String)

    func verify(_ id: WatchID, using client: ChecklistClient) async throws {
        switch self {
        case .none: return
        case let .status(selector, category):
            let rows = try await TicketChoice.readTaxonomy(id, using: client, key: "statuses")
            guard rows.contains(where: {
                $0.id == selector.opaqueID && $0.category == category && $0.directlySelectable
            }) else { throw TicketActionIssue.unavailableSelection }
        case .tags(let assigned):
            let rows = try await TicketChoice.readTaxonomy(id, using: client, key: "tags")
            let eligible = Set(rows.filter { !$0.retired }.map(\.id))
            guard assigned.allSatisfy({ eligible.contains($0.opaqueID) }) else {
                throw TicketActionIssue.unavailableSelection
            }
        case let .worker(selected, policy):
            let workers = try await TicketWorkers.read(id, using: client)
            guard workers.policy == policy, workers.rows.contains(where: selected.matches) else {
                throw TicketActionIssue.unavailableSelection
            }
        case .ticket(let selector):
            let target = try await TicketRevision.fetch(WatchID(id.project, selector), using: client)
            guard target.unavailable == nil else { throw TicketActionIssue.unavailableSelection }
        }
    }
}

struct TicketMutation: Codable, Equatable, Sendable {
    let method: TicketMutationMethod
    let form: TicketActionForm
    let revision: TicketRevision
    let fields: [String: WatchValue]
    var basis: TicketMutationBasis = .none
    var priorStatus: TicketStatusUndo?

    var arguments: [String: WatchValue] {
        fields.merging(["task_id": .string(revision.task), "expected_revision": .integer(revision.version)]) { _, exact in exact }
    }

    func action(
        using client: ChecklistClient, on screen: WatchID, active: @escaping @Sendable () async -> Bool
    ) throws -> OwnerAction {
        guard screen.project.opaqueID == revision.project.opaqueID else { throw TicketActionIssue.stale }
        return try OwnerAction(method.rawValue, project: revision.project, subject: form.rawValue + ":" + screen.id,
                               fields: arguments) {
            guard !Task.isCancelled, await active() else { throw TicketActionIssue.stale }
            let fresh = try await TicketRevision.fetch(revision.id, using: client)
            guard fresh.revision == revision, fresh.unavailable == nil else { throw TicketActionIssue.stale }
            try await basis.verify(revision.id, using: client)
            guard !Task.isCancelled, await active() else { throw TicketActionIssue.stale }
        }
    }

    func result(_ value: WatchValue) throws -> TicketActionResult {
        if method == .preview { return .preview(try TicketArchivePreview(value, revision: revision)) }
        let record = value["task"].fields.isEmpty ? value : value["task"]
        let after = try TicketRevision(id: revision.id, record: record)
        guard after.version > revision.version else { throw ClientError.invalidResponse }
        if method == .archive, fields["action"] == .string("archive") {
            guard record["archived"].bool == true else { throw ClientError.invalidResponse }
            let inverse = TicketMutation(method: .archive, form: .other, revision: after,
                                         fields: ["action": .string("unarchive"), "undo": .boolean(true)])
            let text = fields["cleanup"] == .boolean(true)
                ? "Ticket archived. Cleanup was requested." : "Ticket archived. Files were retained."
            return .changed(inverse, notice: text)
        }
        if method == .archive {
            guard record["archived"].bool == false else { throw ClientError.invalidResponse }
            return .changed(nil, notice: "Ticket unarchived. Previously cleaned files stay unavailable.")
        }
        let inverse = priorStatus?.inverse(after: after, record: record)
        return .changed(inverse, notice: "Ticket updated.")
    }
}

enum TicketActionResult: Sendable {
    case preview(TicketArchivePreview)
    case changed(TicketMutation?, notice: String)
}

struct PendingTicketAction: Sendable {
    let id: String
    let command: TicketMutation
}

struct TicketActionChannel: Sendable {
    let client: ChecklistClient
    let screen: WatchID
    let active: @Sendable () async -> Bool

    func pending() async throws -> PendingTicketAction? {
        for form in TicketActionForm.allCases {
            if let result = try await client.featureCommand(for: form.scope(screen)) {
                guard let data = result.content else { throw ClientError.invalidResponse }
                let command = try JSONDecoder().decode(TicketMutation.self, from: data)
                guard form == command.form, command.revision.project.opaqueID == screen.project.opaqueID else {
                    throw ClientError.invalidResponse
                }
                return PendingTicketAction(id: result.id, command: command)
            }
        }
        return nil
    }

    func send(_ command: TicketMutation, retryID: String? = nil) async throws -> OwnerResult {
        let scope = try await client.currentScope()
        let target = command.form.scope(screen)
        let action = try command.action(using: client, on: screen, active: active)
        if let retryID {
            return try await action.retry(retryID, using: client, scope: scope, feature: target)
        }
        if let pending = try await pending() { throw ClientError.outcomeUnknown(pending.id) }
        let feature = CommandFeature(scope: target, content: try JSONEncoder().encode(command))
        return try await action.send(using: client, scope: scope, feature: feature)
    }

    func finish(_ id: String, command: TicketMutation, result: WatchValue) async throws -> TicketActionResult {
        let effect = try command.result(result)
        let clearDraft = command.form == .edit || command.form == .assignment
        try await client.retireFeature(command.form.scope(screen), commandID: id, removeDraft: clearDraft)
        return effect
    }

    func readDraft<D: Decodable>(_ type: D.Type, form: TicketActionForm) async throws -> D? {
        guard let data = try await client.draft(for: form.scope(screen)) else { return nil }
        return try JSONDecoder().decode(type, from: data)
    }

    func saveDraft<D: Encodable>(_ draft: D, form: TicketActionForm) async throws {
        try await client.saveDraft(JSONEncoder().encode(draft), target: form.scope(screen))
    }
}
