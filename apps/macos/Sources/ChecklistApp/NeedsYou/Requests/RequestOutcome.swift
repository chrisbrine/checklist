import ChecklistOwner
import ChecklistTransport
import Foundation

extension OwnerRequest {
    func guidance(draft: RequestDraft, inspected: Set<EvidenceTarget>) -> OwnerRequestGuidance {
        let explanation = draft.explanation.trimmingCharacters(in: .whitespacesAndNewlines)
        var state = OwnerRequestGuidance(allowed: Set(allowed))
        state.explanationEmpty = explanation.isEmpty
        state.explanationTooLong = explanation.utf8.count > 16_000
        state.hasAnyContent = !explanation.isEmpty
        state.uninspectedEvidence = evidence.filter { !inspected.contains($0) }.map(\.name)
        collectQuestions(draft: draft, into: &state)
        collectFiles(draft: draft, into: &state)
        return state
    }

    func finishCommitted(
        _ result: OwnerResult, response: RequestResponse?, draft: RequestDraft, using client: ChecklistClient
    ) async throws -> (outcome: RequestCommitOutcome, draft: RequestDraft) {
        let resolved = try await consume(result, using: client)
        let shouldClear = OwnerRequestGuidance.clearsDraft(response: response, result: result, resolved: resolved)
        var next = draft
        if shouldClear {
            next = resolved ? RequestDraft() : draft.clearingCommitted()
            if !resolved { try await persistDraft(next, using: client) }
        }
        let leaves = OwnerRequestGuidance.leavesInbox(status: entry.status, response: response, result: result)
        return (RequestCommitOutcome(resolved: resolved, clearedDraft: shouldClear, leavesQueue: leaves), next)
    }

    func persistDraft(_ draft: RequestDraft, using client: ChecklistClient) async throws {
        if draft.isEmpty { try await client.updateDraft(draftScope) { _ in nil } }
        else { try await client.saveDraft(JSONEncoder().encode(draft), target: draftScope) }
    }

    private func collectQuestions(draft: RequestDraft, into state: inout OwnerRequestGuidance) {
        for question in questions { collectQuestion(question, draft: draft, into: &state) }
    }

    private func collectQuestion(_ question: RequestQuestion, draft: RequestDraft, into state: inout OwnerRequestGuidance) {
        do {
            if let value = try question.answer(draft) {
                state.hasAnyContent = true
                if value["result"].string == "not_checked" { state.hasNotChecked = true }
            } else if question.required {
                state.missingQuestions.append(question.prompt); state.missingQuestionIDs.insert(question.id.opaqueID)
            }
        } catch { state.invalidItems.append(question.prompt) }
    }

    private func collectFiles(draft: RequestDraft, into state: inout OwnerRequestGuidance) {
        for file in fileQuestions {
            do {
                if try file.answer(draft) != nil { state.hasAnyContent = true }
                else if file.required {
                    state.missingFiles.append(file.prompt); state.missingFileIDs.insert(file.id.opaqueID)
                }
            } catch { state.invalidItems.append(file.prompt) }
        }
    }
}
