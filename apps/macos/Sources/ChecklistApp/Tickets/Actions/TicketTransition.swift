import ChecklistOwner
import Foundation

package enum TicketTransition: Equatable, Sendable {
    case selected(TicketChoice)
    case cancel
    case reopen

    package func requiresReason(_ target: TicketActionTarget) -> Bool {
        switch self {
        case .cancel, .reopen: true
        case .selected(let status):
            status.canceled || (target.closed && status.category != target.category)
                || (target.superseded && status.category == "queued")
        }
    }

    package func allowed(_ target: TicketActionTarget) -> Bool {
        guard target.unavailable == nil, !target.archived, !target.locked else { return false }
        switch self {
        case .cancel: return !target.closed
        case .reopen: return target.closed || target.superseded
        case .selected(let choice):
            guard choice.directlySelectable else { return false }
            if target.superseded || target.closed { return choice.category == "queued" || choice.category == target.category }
            return true
        }
    }

    package func command(for target: TicketActionTarget, reason: String) throws -> TicketMutation {
        guard let revision = target.revision else { throw TicketActionIssue.revisionRequired }
        guard allowed(target) else { throw TicketActionIssue.actionLocked }
        let text = reason.trimmingCharacters(in: .whitespacesAndNewlines)
        guard text.utf8.count <= 4000, !requiresReason(target) || !text.isEmpty else {
            throw TicketActionIssue.reasonRequired
        }
        var fields: [String: WatchValue] = text.isEmpty ? [:] : ["reason": .string(text)]
        var basis = TicketMutationBasis.none
        switch self {
        case .cancel: fields["action"] = .string("cancel")
        case .reopen: fields["action"] = .string("reopen")
        case .selected(let choice):
            fields["target_status_id"] = .string(choice.selector)
            if choice.category == "queued", target.superseded || target.closed { fields["action"] = .string("reopen") }
            basis = .status(choice.selector, category: choice.category)
        }
        return TicketMutation(method: .transition, form: .other, revision: revision, fields: fields,
                              basis: basis, priorStatus: TicketStatusUndo(target))
    }
}

package struct TicketStatusUndo: Codable, Sendable, Equatable {
    package let selector: String
    package let category: String

    package init?(_ target: TicketActionTarget) {
        guard ["queued", "canceled", "cancelled"].contains(target.category),
              let selector = target.record["status_id"].textValue else { return nil }
        self.selector = selector
        category = target.category
    }

    package func inverse(after: TicketRevision, record: WatchValue) -> TicketMutation? {
        guard let current = record["status_id"].textValue, current.opaqueID != selector.opaqueID else { return nil }
        let fields: [String: WatchValue] = [
            "target_status_id": .string(selector),
            "reason": .string("Undo the previous ticket status change"),
        ]
        return TicketMutation(method: .transition, form: .other, revision: after, fields: fields,
                              basis: .status(selector, category: category))
    }
}
