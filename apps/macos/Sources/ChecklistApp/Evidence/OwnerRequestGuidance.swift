import AppKit
import ChecklistStyle
import ChecklistTransport
import SwiftUI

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

    package func menuSubtitle(for action: RequestResponse) -> String? {
        if let reason = blockedReason(for: action) { return reason }
        switch action {
        case .partial: return "Saves your reply and keeps this request open until required items are answered."
        case .clarification: return "Sends your question and keeps this request open in Needs You."
        case .cannotDo: return "Sends your explanation and keeps this request open in Needs You."
        default: return nil
        }
    }

    package func confirmationMessage(for action: RequestResponse, title: String, formRevision: Int64) -> String {
        let header = "\(title) · form \(formRevision)"
        switch action {
        case .answer where hasNotChecked:
            return "\(header). Records Not checked with your reason and keeps this request open in Needs You."
        case .answer: return "\(header). Sends your complete answer and closes this request."
        case .partial:
            let tail = missingAnswerParts.isEmpty ? "all required items are answered" : missingAnswerParts.joined(separator: "; ")
            return "\(header). Saves your reply and keeps this request open in Needs You until: \(tail)."
        case .clarification: return "\(header). Sends your clarification question and keeps this request open in Needs You."
        case .cannotDo: return "\(header). Sends your explanation and keeps this request open in Needs You."
        default: return header
        }
    }

    package func stayOpenMessage(after action: RequestResponse?) -> String {
        let saved: String = switch action {
        case .partial: "Partial answer saved."
        case .clarification: "Clarification request saved."
        case .cannotDo: "Cannot do response saved."
        case .answer: "Response saved with Not checked."
        default: "Response saved."
        }
        let remaining = missingAnswerParts.joined(separator: "; ")
        if remaining.isEmpty {
            return "\(saved) Your sent inputs were cleared. This request stays open in Needs You until you send a final answer or cancel it."
        }
        return "\(saved) Your sent inputs were cleared. This request stays open in Needs You until you complete: \(remaining)."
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

package struct OwnerRequiredLabel: View {
    let text: String
    package init(_ text: String) { self.text = text }
    package var body: some View {
        Text(text).checklistFont(.captionStrong).foregroundStyle(StatusPillColors.foreground(category: "blocked"))
    }
}

package struct OwnerStayOpenBanner: View {
    let text: String
    package init(_ text: String) { self.text = text }
    package var body: some View {
        Label(text, systemImage: "info.circle")
            .checklistFont(.callout).fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading).checklistCard(padding: Spacing.control)
    }
}

package struct OwnerUnretainedFileRow: View {
    let record: WatchValue
    package init(record: WatchValue) { self.record = record }
    package var body: some View {
        LabeledContent(record["name"].string ?? "Recorded file") {
            Text(["File not retained", record["sha256"].string, record["recorded_at"].string]
                .compactMap { $0 }.joined(separator: " · ")).textSelection(.enabled)
        }.checklistFont(.caption)
    }
}

package struct OwnerCheckInstructions: View {
    let command: WatchValue
    package init(command: WatchValue) { self.command = command }
    package var body: some View {
        if let text = command["text"].string { instructions(text) }
    }

    private func instructions(_ text: String) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text("Run this check").checklistFont(.bodyStrong)
            if let reason = command["reason"].string { Text(reason) }
            Text(verbatim: text).checklistFont(.codeCallout).textSelection(.enabled)
            if let directory = command["working_directory"].string { Text("In \(directory)").textSelection(.enabled) }
            if let expected = command["expected_result"].string { Text("Expected result · \(expected)") }
            Button("Copy command", systemImage: "document.on.document") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(text, forType: .string)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading).checklistCard(padding: Spacing.control)
    }
}

package struct OwnerRequestFooter: View {
    let actions: [RequestResponse]
    let unavailable: Set<RequestResponse>
    let guidance: OwnerRequestGuidance?
    let respond: (RequestResponse) -> Void

    package init(
        actions: [RequestResponse], unavailable: Set<RequestResponse>,
        guidance: OwnerRequestGuidance? = nil, respond: @escaping (RequestResponse) -> Void
    ) {
        (self.actions, self.unavailable, self.guidance, self.respond) = (actions, unavailable, guidance, respond)
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if let hint = primaryHint { OwnerStepHint(text: hint) }
            ViewThatFits(in: .horizontal) {
                HStack { alternatives; Spacer(); send }
                VStack(alignment: .leading, spacing: Spacing.small) { alternatives; send }
            }
        }
        .padding(.horizontal, Spacing.page).padding(.vertical, Spacing.control).background(.bar)
    }

    private var primary: RequestResponse? {
        actions.contains(.answer) ? .answer : (actions.contains(.partial) ? .partial : nil)
    }

    private var primaryHint: String? {
        guard let primary else { return nil }
        if let reason = guidance?.blockedReason(for: primary) { return reason }
        if unavailable.contains(primary) { return "Cannot send this response right now." }
        return primary == .partial
            ? "Partial answers save your reply and keep this request open until remaining required items are answered." : nil
    }

    @ViewBuilder private var send: some View {
        if let primary {
            Button(primary.title) { respond(primary) }
                .buttonStyle(.borderedProminent).tint(.checklistAccent)
                .keyboardShortcut(.return, modifiers: .command)
                .disabled(unavailable.contains(primary))
                .accessibilityHint(guidance?.blockedReason(for: primary) ?? "")
        }
    }

    @ViewBuilder private var alternatives: some View {
        let otherActions = actions.filter { $0 != primary }
        if !otherActions.isEmpty {
            Menu("Other response") { ForEach(otherActions, id: \.self) { alternativeButton($0) } }
        }
    }

    private func alternativeButton(_ action: RequestResponse) -> some View {
        let subtitle = guidance?.menuSubtitle(for: action)
        return Button(role: action == .cancel ? .destructive : nil) { respond(action) } label: {
            Text(action.title)
            if let subtitle { Text(subtitle) }
        }
        .disabled(unavailable.contains(action))
    }
}
