import ChecklistTransport
import Foundation

package enum RequestResponse: String, CaseIterable, Hashable, Sendable {
    case answer, partial, clarification, cannotDo = "cannot_do", snooze, unsnooze, cancel

    package var title: String {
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

package struct RequestCommitOutcome: Equatable, Sendable {
    package let resolved: Bool
    package let clearedDraft: Bool
    package let leavesQueue: Bool

    package init(resolved: Bool, clearedDraft: Bool, leavesQueue: Bool) {
        (self.resolved, self.clearedDraft, self.leavesQueue) = (resolved, clearedDraft, leavesQueue)
    }
}

package struct OwnerRequestGuidance: Equatable, Sendable {
    package var allowed: Set<RequestResponse> = []
    package var missingQuestions: [String] = []
    package var missingQuestionIDs: Set<OpaqueID> = []
    package var missingFiles: [String] = []
    package var missingFileIDs: Set<OpaqueID> = []
    package var uninspectedEvidence: [String] = []
    package var invalidItems: [String] = []
    package var hasNotChecked = false
    package var explanationEmpty = true
    package var explanationTooLong = false
    package var hasAnyContent = false

    package init(allowed: Set<RequestResponse> = []) { self.allowed = allowed }

    package var needsNotCheckedReason: Bool { hasNotChecked && explanationEmpty }

    package var missingAnswerParts: [String] {
        var parts: [String] = []
        if !missingQuestions.isEmpty { parts.append("Answer \(Self.quotedList(missingQuestions))") }
        if !missingFiles.isEmpty { parts.append("Attach \(Self.quotedList(missingFiles))") }
        if needsNotCheckedReason { parts.append("Add an explanation for Not checked") }
        else if !hasNotChecked, !uninspectedEvidence.isEmpty { parts.append("Inspect \(Self.quotedList(uninspectedEvidence))") }
        return parts
    }

    package func blockedReason(for action: RequestResponse) -> String? {
        guard allowed.contains(action) else { return "This action is not offered for this request." }
        if [.snooze, .unsnooze, .cancel].contains(action) { return nil }
        if !invalidItems.isEmpty { return "Check your answer for \(Self.quotedList(invalidItems))." }
        if explanationTooLong { return "Shorten your explanation to 16,000 bytes or less." }
        return actionRequirement(for: action)
    }

    private func actionRequirement(for action: RequestResponse) -> String? {
        switch action {
        case .answer:
            return missingAnswerParts.isEmpty ? nil : "To send your answer: \(missingAnswerParts.joined(separator: "; "))."
        case .partial:
            if needsNotCheckedReason { return "Add an explanation for Not checked before sending a partial answer." }
            return hasAnyContent ? nil : "Answer at least one question, attach a file, or add an explanation to send a partial answer."
        case .clarification:
            return explanationEmpty ? "Add an explanation in the box above to ask for clarification." : nil
        case .cannotDo:
            return explanationEmpty ? "Add an explanation in the box above to explain why you cannot do this." : nil
        case .snooze, .unsnooze, .cancel: return nil
        }
    }

    package static func leavesInbox(status: InboxStatus, response: RequestResponse?, result: OwnerResult) -> Bool {
        guard case .committed(_, let data) = result else { return false }
        let body = data["request"] == .null ? data : data["request"]
        if ["answered", "canceled", "cancelled"].contains(body["state"].string ?? "") {
            return status == .open || status == .snoozed
        }
        let snoozed = body["owner_snoozed"].bool
        if status == .open { return response == .snooze || snoozed == true }
        if status == .snoozed { return response == .unsnooze || snoozed == false }
        return false
    }

    package static func clearsDraft(response: RequestResponse?, result: OwnerResult, resolved: Bool) -> Bool {
        if resolved { return true }
        if let response { return [.answer, .partial, .clarification, .cannotDo, .cancel].contains(response) }
        if case .committed(_, let data) = result { return data["response"] != .null || data["complete"] != .null }
        return false
    }

    package static func quotedList(_ items: [String]) -> String {
        items.map { item in
            let compact = item.trimmingCharacters(in: .whitespacesAndNewlines)
            return "“\(compact.count > 90 ? String(compact.prefix(87)) + "…" : compact)”"
        }.joined(separator: ", ")
    }
}
