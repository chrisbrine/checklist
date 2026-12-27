import ChecklistMedia
import ChecklistOwner
import ChecklistTransport
import Foundation

/// Stored with the feature command so a retry after relaunch can verify the
/// original selection without trusting a new page or a replacement draft.
struct IntakeCheck: Codable, Sendable {
    struct Stamp: Codable, Sendable {
        let id: String
        let digest: String

        init(_ value: WatchValue) throws {
            id = try value.requiredText("id")
            _ = try value.requiredRevision()
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.sortedKeys]
            let bound = value.ownerFields([
                "id", "project_id", "revision", "state", "enabled", "title", "key", "task_id", "round_id",
                "type_id", "type_revision", "type_revision_id", "draft_revision", "draft_revision_id",
                "adopted_revision_id", "observed_type_token", "observed_context_token", "context_attention",
                "project_context_approval_required", "manifest", "manifest_id", "target_id", "target",
                "plan_id", "plan", "confirmed_plan_id", "row_count"
            ])
            digest = try encoder.encode(bound).ownerDigest
        }

        func require(_ value: WatchValue) throws {
            guard try Self(value).digest == digest else { throw WatchIssue.changed }
        }
    }

    var revision: Int64?
    var type: Stamp?
    var round: Stamp?
    var item: Stamp?
    var ticket: Stamp?
    var search: String?
    var cursor: String?
    var intake: Stamp?
    var publication: MediaPublication.Summary?

    init(_ state: IntakeState) throws {
        if state.type == .null { revision = state.projectRevision }
        else { type = try Stamp(state.type) }
        if state.round != .null { round = try Stamp(state.round) }
        if state.item != .null { item = try Stamp(state.item) }
        if state.ticket != .null {
            ticket = try Stamp(state.ticket)
            search = state.search
            cursor = state.ticketPage.current
        }
        if let plan = state.plan { intake = try Stamp(plan.record) }
        publication = try state.publication?.summary()
    }

    func verify(_ api: MediaClient) async throws {
        if let revision {
            let current = try await api.query("media_navigation")
            guard current["revision"].integer == revision else { throw WatchIssue.changed }
        }
        if let type { try await type.require(api.exact(.type(type.id))) }
        if let round {
            try await round.require(api.exact(.roundHeader(round.id)))
            try await verifyTargets(api, roundID: round.id)
        }
        try Task.checkCancellation()
    }

    private func verifyTargets(_ api: MediaClient, roundID: String) async throws {
        if let item { try await item.require(api.exact(.item(round: roundID, id: item.id))) }
        if let ticket {
            let page = try await api.tickets(text: search ?? "", after: cursor)
            try ticket.require(page.requireArray("tasks").checked(project: api.project).exact(ticket.id))
        }
        if let intake {
            let current = try await api.query("media_intake_get", ["intake_id": .string(intake.id)])
            try intake.require(current)
        }
        if let publication {
            let value = try await MediaPublication.read(api.client, project: api.project, round: roundID)
            guard try value.summary() == publication else { throw WatchIssue.changed }
        }
    }
}
