import ChecklistOwner
import ChecklistTransport

struct MediaReadySet: Sendable {
    private let plan: MediaPublication

    var titles: [String] { plan.items.map(\.title) }

    static func read(_ client: ChecklistClient, project: String, round: String) async throws -> Self {
        try await Self(plan: .read(client, project: project, round: round))
    }

    func action(_ client: ChecklistClient, project: String) async throws -> OwnerAction {
        let staged = try await plan.staged(using: client, project: project)
        var fields: [String: WatchValue] = [
            "round_id": .string(staged.round), "expected_revision": .integer(staged.revision),
            "observed_context_token": .string(staged.contextToken)
        ]
        if let selection = staged.stagedSelection { fields["selection"] = .object(["staged": .string(selection)]) }
        else { fields["items"] = .array(staged.items.map(\.wire)) }
        let shown = try plan.summary()
        let round = staged.round
        return try OwnerAction("media_round_publish", project: project, subject: round, fields: fields) {
            let current = try await Self.read(client, project: project, round: round)
            guard try current.plan.summary() == shown else { throw WatchIssue.changed }
        }
    }
}
