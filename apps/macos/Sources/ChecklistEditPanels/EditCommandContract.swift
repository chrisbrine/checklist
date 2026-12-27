import ChecklistOwner
import ChecklistTicketActions
import ChecklistTransport
import Foundation

/// Pure command builders shared by the T5 quick panels and native edit hosts.
/// Every builder delegates directly to `ChecklistTicketActions` so shared and native routes sign identical arguments.
enum EditCommandContract {
    static func readiness(target: TicketActionTarget, ready: Bool) throws -> TicketMutation {
        guard target.unavailable == nil else { throw TicketActionIssue.stale }
        guard !target.archived, !target.closed, !target.superseded else { throw TicketActionIssue.actionLocked }
        guard let revision = target.revision else { throw TicketActionIssue.revisionRequired }
        if ready {
            let brief = target.record["brief"].string?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            guard !brief.isEmpty else { throw TicketActionIssue.invalidDraft }
        }
        let patch: WatchValue = .object(["readiness": .string(ready ? "ready" : "draft")])
        return TicketMutation(method: .edit, form: .other, revision: revision, fields: ["patch": patch])
    }

    static func priority(target: TicketActionTarget, to next: TicketPriority) throws -> TicketMutation {
        guard target.unavailable == nil else { throw TicketActionIssue.stale }
        guard target.record["needs_epic"].bool != true else { throw TicketActionIssue.invalidDraft }
        var draft = try TicketEditDraft(target)
        draft.content.priority = next
        return try draft.command()
    }

    static func tags(target: TicketActionTarget, to selected: [String]) throws -> TicketMutation {
        guard target.unavailable == nil else { throw TicketActionIssue.stale }
        guard target.record["needs_epic"].bool != true else { throw TicketActionIssue.invalidDraft }
        var draft = try TicketEditDraft(target)
        draft.content.tags = selected
        return try draft.command()
    }

    static func assignment(
        target: TicketActionTarget,
        choice: TicketAssignmentChoice,
        reason: String
    ) throws -> TicketMutation {
        guard target.unavailable == nil else { throw TicketActionIssue.stale }
        guard !target.locked, !target.archived else { throw TicketActionIssue.actionLocked }
        var draft = try TicketAssignmentDraft(target, choice: choice)
        draft.reason = reason
        return try draft.command()
    }
}
