import ChecklistOwner
import ChecklistTransport

package enum TriageMembershipChange: String, CaseIterable, Identifiable {
    case add, remove

    package var id: Self { self }
    package var title: String { self == .add ? "Add tickets" : "Remove tickets" }
}

extension GroupCommand {
    package static func membership(_ change: TriageMembershipChange, ticket: GroupTicket, triage: GroupRecord) throws -> Self {
        guard triage.kind == .triage, triage.id.project.opaqueID == ticket.id.project.opaqueID,
              !triage.archived || change == .remove else { throw ClientError.invalidRequest }
        let isMember = try triage.memberIDs().contains(ticket.id.id.opaqueID)
        guard isMember == (change == .remove) else { throw ClientError.stale }
        return bound(triage, method: "group_membership", fields: [
            "action": .string(change.rawValue),
            "task_id": .string(ticket.id.id),
            "expected_task_revision": .integer(ticket.revision),
        ])
    }

    package static func move(_ ticket: GroupTicket, from: GroupRecord?, to: GroupRecord) throws -> Self {
        guard to.kind == .epic, !to.archived, from?.kind != .triage,
              to.id.project.opaqueID == ticket.id.project.opaqueID,
              ticket.epic == from?.id, from?.id != to.id else { throw ClientError.invalidRequest }
        var fields: [String: WatchValue] = [
            "action": .string(from == nil ? "add" : "move"),
            "task_id": .string(ticket.id.id),
            "expected_task_revision": .integer(ticket.revision),
        ]
        if let from {
            fields["from_epic_id"] = .string(from.id.id)
            fields["from_epic_revision"] = .integer(from.revision)
        }
        return bound(to, method: "group_membership", fields: fields, also: from.map { [$0.revisionBasis] } ?? [])
    }
}
