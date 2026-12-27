import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package struct TicketBulkClient: Sendable {
    package let client: ChecklistClient
    package let project: String

    package init(client: ChecklistClient, project: String) {
        (self.client, self.project) = (client, project)
    }

    private var feature: DraftScope { .init(projectID: project, form: "ticket-bulk") }
    private var receiptDraft: DraftScope { .init(projectID: project, form: "ticket-bulk-receipt") }

    package func preview(_ plan: TicketBulkPlan) async throws -> TicketBulkPreview {
        try checkProject(plan)
        let action = try plan.action(preview: true)
        let result = try await action.send(using: client, scope: client.currentScope())
        guard case .committed(let command, let data) = result else { throw ClientError.outcomeUnknown(result.id) }
        return try TicketBulkPreview(data, command: command, plan: plan)
    }

    package func apply(_ plan: TicketBulkPlan) async throws -> TicketBulkReceipt {
        try checkProject(plan)
        let action = try plan.action(preview: false)
        let content = try JSONEncoder().encode(plan)
        let result = try await observe {
            try await action.submit(using: client, scope: client.currentScope(), feature: .init(scope: feature, content: content))
        }
        return try await settle(result, plan: plan)
    }

    /// Report a Triage membership change after the preview separately from other bulk conflicts,
    /// both for a first send and for a recovered or retried apply.
    private func observe(_ send: () async throws -> CommandReceipt) async throws -> OwnerResult {
        let receipt: CommandReceipt
        do { receipt = try await send() }
        catch ClientError.outcomeUnknown(let id) { return .pending(id) }
        do {
            return try await OwnerResult.observe(receipt, feature: feature, using: client)
        } catch ClientError.refused(let status, "BULK_CONFLICT") {
            throw TicketBulkMembershipConflict(rejection: receipt.body)
                ?? ClientError.refused(status: status, code: "BULK_CONFLICT")
        }
    }

    package func pending() async throws -> PendingTicketBulk? {
        guard let pending = try await client.featureCommand(for: feature) else { return nil }
        guard let content = pending.content else { throw ClientError.invalidResponse }
        let plan = try JSONDecoder().decode(TicketBulkPlan.self, from: content)
        try checkProject(plan)
        return .init(id: pending.id, plan: plan)
    }

    package func recover(expected: String? = nil) async throws -> TicketBulkReceipt? {
        guard let pending = try await pending() else { return nil }
        guard expected == nil || pending.id.opaqueID == expected.opaqueID else { throw ClientError.stale }
        let action = try pending.plan.action(preview: false)
        let result = try await observe { try await action.resubmit(pending.id, using: client, scope: client.currentScope()) }
        return try await settle(result, plan: pending.plan)
    }

    package func hasPending() async throws -> Bool {
        try await client.featureCommand(for: feature) != nil
    }

    package func previousReceipt() async throws -> TicketBulkReceipt? {
        guard let bytes = try await client.draft(for: receiptDraft) else { return nil }
        let receipt = try JSONDecoder().decode(TicketBulkReceipt.self, from: bytes)
        guard receipt.project.opaqueID == project.opaqueID else { throw ClientError.invalidResponse }
        return receipt.isUndo ? nil : receipt
    }

    package func undoPlan(_ receipt: TicketBulkReceipt) async throws -> TicketBulkPlan {
        guard !receipt.isUndo, receipt.project.opaqueID == project.opaqueID else { throw ClientError.invalidRequest }
        let latest = try await currentTargets(receipt.targets)
        return try TicketBulkPlan(project: project, targets: latest, change: .undo(receipt.command))
    }

    private func currentTargets(_ old: [TicketBulkTarget]) async throws -> [TicketBulkTarget] {
        let live = try await summaryTargets(old, archived: false)
        let archived = try await summaryTargets(old, archived: true)
        var observed: [OpaqueID: TicketBulkTarget] = [:]
        for target in live + archived {
            guard observed.updateValue(target, forKey: target.id) == nil else { throw ClientError.stale }
        }
        return old.map { observed[$0.id] ?? $0 }
    }

    private func summaryTargets(_ old: [TicketBulkTarget], archived: Bool) async throws -> [TicketBulkTarget] {
        let filter = try watchTicketFilter([
            "keys": .array(old.map { .string($0.key) }),
            "fields": .array(["project_id", "key", "revision"].map(WatchValue.string)),
        ])
        let path = ["v1", "projects", project, "tickets"]
        let query = [filter, .init(name: "archived", value: String(archived)), .init(name: "limit", value: "200")]
        let value = try await client.ownerRead(path, project: project, arguments: query)
        guard value["has_more"].bool == false else { throw ClientError.invalidResponse }
        let ids = Set(old.map(\.id))
        let rows = try value.requireArray("tasks").compactMap { WatchRow($0, project: project) }
        return try rows.filter { ids.contains($0.id.id.opaqueID) }.map { try TicketBulkTarget($0, project: project) }
    }

    private func checkProject(_ plan: TicketBulkPlan) throws {
        guard plan.project.opaqueID == project.opaqueID,
              (1...200).contains(plan.targets.count), Set(plan.targets.map(\.id)).count == plan.targets.count
        else { throw ClientError.invalidRequest }
    }

    private func settle(_ result: OwnerResult, plan: TicketBulkPlan) async throws -> TicketBulkReceipt {
        guard case .committed(let command, let data) = result else { throw ClientError.outcomeUnknown(result.id) }
        let receipt = try TicketBulkReceipt(data, command: command, plan: plan)
        try await client.saveDraft(JSONEncoder().encode(receipt), target: receiptDraft)
        try await client.retireFeature(feature, commandID: command)
        return receipt
    }
}

package struct PendingTicketBulk: Sendable {
    package let id: String
    package let plan: TicketBulkPlan
}
