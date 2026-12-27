import ChecklistOwner
import ChecklistTransport
import Foundation

package enum TicketAssignmentChoice: Codable, Equatable, Sendable {
    case unassigned, owner, worker(TicketWorker, policy: Int64)

    package var value: WatchValue {
        switch self {
        case .unassigned: .object(["kind": .string("unassigned")])
        case .owner: .object(["kind": .string("human")])
        case .worker(let worker, _): worker.value
        }
    }

    package var name: String {
        switch self {
        case .unassigned: "Unassigned"
        case .owner: "Me"
        case .worker(let worker, _): worker.label
        }
    }

    package var reasonLimit: Int {
        if case .worker = self { return 2000 }
        return 4000
    }

    package func requiresReason(_ existing: WatchValue) -> Bool {
        if case .worker = self { return true }
        let prior = existing["kind"].string ?? existing.string ?? "unassigned"
        return prior != "unassigned" && !prior.isEmpty && prior != value["kind"].string
    }

    package func sameAuthority(as other: Self?) -> Bool {
        guard let other else { return false }
        if case let .worker(worker, policy) = self, case let .worker(candidate, currentPolicy) = other {
            return worker.matches(candidate) && policy == currentPolicy
        }
        return self == other
    }
}

package struct TicketAssignmentDraft: Codable, Equatable, Sendable {
    package let revision: TicketRevision
    package let existing: WatchValue
    package var choice: TicketAssignmentChoice
    package var reason = ""

    package init(_ target: TicketActionTarget, choice: TicketAssignmentChoice) throws {
        guard let revision = target.revision else { throw TicketActionIssue.revisionRequired }
        self.revision = revision
        self.choice = choice
        existing = target.record["planned_assignee"]
    }

    package var validReason: Bool {
        let text = reason.trimmingCharacters(in: .whitespacesAndNewlines)
        return text.utf8.count <= choice.reasonLimit && (!choice.requiresReason(existing) || !text.isEmpty)
    }

    package func command() throws -> TicketMutation {
        guard validReason else { throw TicketActionIssue.reasonRequired }
        let text = reason.trimmingCharacters(in: .whitespacesAndNewlines)
        var patch = ["planned_assignee": choice.value]
        if !text.isEmpty { patch["assignment_reason"] = .string(text) }
        return TicketMutation(method: .edit, form: .assignment, revision: revision,
                              fields: ["patch": .object(patch)], basis: basis)
    }

    private var basis: TicketMutationBasis {
        if case let .worker(worker, policy) = choice { return .worker(worker, policy: policy) }
        return .none
    }
}
