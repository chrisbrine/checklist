import ChecklistOwner
import Foundation
import os

final class AnswerPermission: Sendable {
    private let valid = OSAllocatedUnfairLock(initialState: true)
    private let installation: InstallationScope

    init(_ installation: InstallationScope) { self.installation = installation }

    func revoke() { valid.withLock { $0 = false } }
    func check(_ current: InstallationScope) throws {
        guard current == installation, valid.withLock({ $0 }) else { throw WatchIssue.changed }
    }
}

struct AnswerPlan {
    let version: UUID
    let response: RequestResponse
    let action: OwnerAction
    let draft: RequestDraft

    func feature(_ scope: DraftScope) throws -> CommandFeature {
        try CommandFeature(scope: scope, content: JSONEncoder().encode(SentFields(self)))
    }
}

struct SentFields: Codable, Sendable {
    let verb: String
    let fields: [OpaqueID: Int]
    let lists: [OpaqueID: Int]

    init(_ plan: AnswerPlan) {
        verb = plan.response.rawValue
        fields = plan.draft.history.fields.mapValues(\.version)
        lists = plan.draft.history.lists.mapValues(\.version)
    }

    func clear(_ draft: inout RequestDraft) {
        let note = RequestDraft.note
        if fields[note] == draft.history.fields[note]?.version { draft.explanation = "" }
        guard verb != RequestResponse.cancel.rawValue else { return }
        for key in Set(draft.text.keys).union(draft.selections.keys) where fields[key] == draft.history.fields[key]?.version {
            draft.text[key] = nil
            draft.selections[key] = nil
        }
        for key in Array(draft.files.keys) where lists[key] == draft.history.lists[key]?.version {
            draft.files[key] = nil
            if fields[key] == draft.history.fields[key]?.version { draft.fileNotes[key] = nil }
        }
    }
}

extension RequestDesk {
    func plan(_ response: RequestResponse, with proposed: RequestDraft? = nil) throws -> AnswerPlan {
        guard let request, fresh, !changed, !sending, result?.isPending != true,
              !draft.history.unresolved else { throw WatchIssue.changed }
        let answers = proposed ?? draft
        let action = try request.action(response, draft: answers, inspected: inspected, client: client)
        return AnswerPlan(version: version, response: response, action: action, draft: answers)
    }

    /// Reserve synchronously. Presentation is checked on the transport actor
    /// after the final context read, immediately before using the device signer.
    func reserve(_ plan: AnswerPlan) throws -> AnswerPermission {
        guard let installation, fresh, plan.version == version, !changed, !sending, result?.isPending != true else {
            throw WatchIssue.changed
        }
        let permit = AnswerPermission(installation)
        permission = permit
        sending = true
        return permit
    }

    func send(_ plan: AnswerPlan, permit: AnswerPermission) async throws -> RequestCommitOutcome? {
        guard permit === permission, let request, let installation else { throw WatchIssue.changed }
        defer { sending = false; permission = nil }
        let feature = try plan.feature(request.draftScope)
        if state == .held { try? await flush() }
        try permit.check(installation)
        try await client.checkRoom(plan.action.intent, feature: feature, in: installation)
        let receipt = try await ChecklistClient.$checkPresentation.withValue(permit.check) {
            try await plan.action.send(using: client, scope: installation, feature: feature)
        }
        return try await apply(receipt, content: feature.content, for: request)
    }

    func recover(_ id: String, for request: OwnerRequest) async throws -> RequestCommitOutcome? {
        guard !sending else { throw WatchIssue.changed }
        sending = true
        defer { sending = false }
        guard let link = try await client.featureCommand(for: request.draftScope),
              link.id.opaqueID == id.opaqueID else { throw WatchIssue.changed }
        let receipt = try await OwnerResult.recoverFeature(id, target: request.draftScope, using: client)
        if receipt.isPending, try await client.answerAbsent(id, at: request.draftScope) {
            retry = try? original(content: link.content, arguments: link.arguments, form: request)
        } else { retry = nil }
        return try await apply(receipt, content: link.content, for: request)
    }

    func apply(_ receipt: OwnerResult, content: Data?, for form: OwnerRequest) async throws -> RequestCommitOutcome? {
        guard form.draftScope == request?.draftScope else { throw WatchIssue.changed }
        result = receipt
        guard case .committed(let id, let data) = receipt else { return nil }
        let sent = try content.map { try JSONDecoder().decode(SentFields.self, from: $0) }
        let verb = sent.flatMap { RequestResponse(rawValue: $0.verb) }
        let body = data["request"] == .null ? data : data["request"]
        let resolved = body["id"] == form.record["id"] && ["answered", "canceled", "cancelled"].contains(body["state"].string ?? "")
        let clear = OwnerRequestGuidance.clearsDraft(response: verb, result: receipt, resolved: resolved)
        if clear, let sent {
            sent.clear(&draft)
            edited()
            try await flush()
        }
        try await client.retireFeature(form.draftScope, commandID: id)
        invalidate()
        return RequestCommitOutcome(resolved: resolved, clearedDraft: clear,
                                    leavesQueue: OwnerRequestGuidance.leavesInbox(status: form.entry.status,
                                                                                 response: verb, result: receipt))
    }
}
