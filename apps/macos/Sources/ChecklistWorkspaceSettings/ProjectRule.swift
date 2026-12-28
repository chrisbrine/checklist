import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation

package enum AgentRule: String, Sendable {
    case allowed, ownerOnly = "owner_only"

    package init?(_ settings: WatchValue) {
        guard let value = settings["policy"]["agent_rule_changes"].string else { return nil }
        self.init(rawValue: value)
    }

    @discardableResult
    package func save(_ client: ChecklistClient, project: WatchID, observed: WatchValue,
                      confirmedScope: InstallationScope? = nil) async throws -> OwnerResult {
        let scope = try await client.currentProjectScope(project.project)
        guard confirmedScope == nil || confirmedScope == scope else { throw ClientError.stale }
        let change = try AgentRuleConfirmation(scope: scope, project: project, observed: observed, target: self)
        let result = try await change.action(client).send(using: client, scope: scope, feature: .init(scope: change.journal))
        return try await change.finish(result, using: client)
    }
}

struct AgentRuleConfirmation: Equatable, Sendable {
    let scope: InstallationScope
    let project: WatchID
    let observed: WatchValue
    let revision: Int64
    let previous: AgentRule
    let target: AgentRule

    init(scope: InstallationScope, project: WatchID, observed: WatchValue, target: AgentRule) throws {
        guard !project.project.isEmpty, project == WatchID(project.project, project.project),
              observed["id"].string.opaqueID == project.id.opaqueID,
              let previous = AgentRule(observed), previous != target else { throw ClientError.invalidResponse }
        self.scope = scope
        self.project = project
        self.observed = observed
        revision = try observed.requiredRevision()
        self.previous = previous
        self.target = target
    }

    var journal: DraftScope { Self.journal(project.project) }

    static func journal(_ project: String) -> DraftScope {
        DraftScope(projectID: project, form: "agent-rule")
    }

    func verify(_ client: ChecklistClient) async throws {
        guard try await client.currentProjectScope(project.project) == scope else { throw ClientError.stale }
        let fresh = try await client.ownerRead(["v1", "projects", project.project, "settings"], project: project.project)
        guard try await client.currentProjectScope(project.project) == scope,
              fresh["id"].string.opaqueID == project.id.opaqueID,
              fresh["revision"].integer == revision, AgentRule(fresh) == previous else { throw WatchIssue.changed }
    }

    func action(_ client: ChecklistClient) throws -> OwnerAction {
        try OwnerAction("project_settings_save", project: project.project, subject: project.id, fields: [
            "expected_revision": .integer(revision),
            "policy": .object(["agent_rule_changes": .string(target.rawValue)])
        ]) { try await verify(client) }
    }

    func finish(_ result: OwnerResult, using client: ChecklistClient) async throws -> OwnerResult {
        guard try await client.currentProjectScope(project.project) == scope else { throw ClientError.stale }
        if case .committed(let id, _) = result {
            try await client.retireFeature(journal, commandID: id)
        }
        return result
    }
}

/// A new view can recover the original intent even after the settings revision has advanced.
struct AgentRulePending {
    let commandID: String
    let confirmation: AgentRuleConfirmation

    static func load(_ client: ChecklistClient, project: WatchID) async throws -> Self? {
        let scope = try await client.currentProjectScope(project.project)
        let journal = AgentRuleConfirmation.journal(project.project)
        guard let record = try await client.featureCommand(for: journal) else { return nil }
        let fields = try JSONDecoder().decode(WatchValue.self, from: record.arguments)
        guard fields["project_id"].string.opaqueID == project.project.opaqueID,
              let target = AgentRule(fields) else { throw ClientError.invalidResponse }
        let previous: AgentRule = target == .allowed ? .ownerOnly : .allowed
        let observed: WatchValue = .object([
            "id": .string(project.project), "revision": fields["expected_revision"],
            "policy": .object(["agent_rule_changes": .string(previous.rawValue)])
        ])
        let change = try AgentRuleConfirmation(scope: scope, project: project, observed: observed, target: target)
        guard try await client.currentProjectScope(project.project) == scope else { throw ClientError.stale }
        return Self(commandID: record.id, confirmation: change)
    }

    func reconcile(_ client: ChecklistClient, retryIfAbsent: Bool) async throws -> OwnerResult {
        let change = confirmation
        guard try await client.currentProjectScope(change.project.project) == change.scope else { throw ClientError.stale }
        if let receipt = try await client.recoverCommand(commandID) {
            return try await settle(receipt, using: client)
        }
        guard retryIfAbsent, try await client.answerAbsent(commandID, at: change.journal) else { return .pending(commandID) }
        do {
            try await change.verify(client)
            let result = try await change.action(client).retry(commandID, using: client, scope: change.scope, feature: change.journal)
            return try await change.finish(result, using: client)
        } catch WatchIssue.changed {
            // Only a second authoritative absence can retire a superseded, unsent change.
            guard let receipt = try await client.recoverCommand(commandID, retiringAbsence: true)
            else { throw WatchIssue.changed }
            return try await settle(receipt, using: client)
        }
    }

    func isRetired(using client: ChecklistClient) async throws -> Bool {
        guard try await client.currentProjectScope(confirmation.project.project) == confirmation.scope else { return false }
        return try await client.featureCommand(for: confirmation.journal)?.id.opaqueID != commandID.opaqueID
    }

    private func settle(_ receipt: CommandReceipt, using client: ChecklistClient) async throws -> OwnerResult {
        let result = try await OwnerResult.observe(receipt, feature: confirmation.journal, using: client)
        return try await confirmation.finish(result, using: client)
    }
}

@MainActor @Observable
final class AgentRuleController {
    private(set) var choice: AgentRule?
    private(set) var confirmation: AgentRuleConfirmation?
    private(set) var pending: AgentRulePending?
    private(set) var issue: WatchIssue?
    private(set) var busy = false
    private var generation = 0

    func select(_ rule: AgentRule, current: AgentRule) {
        guard !busy, pending == nil else { return }
        choice = rule == current ? nil : rule
        cancel()
        issue = nil
    }

    func cancel() {
        generation += 1
        confirmation = nil
    }

    func restore(client: ChecklistClient, project: WatchID) async {
        guard !busy, pending == nil else { return }
        busy = true
        defer { busy = false }
        do {
            pending = try await AgentRulePending.load(client, project: project)
            if let pending { choice = pending.confirmation.target }
        } catch { issue = WatchIssue(error) }
    }

    /// Read the current value only when the owner asks. The shared page supplies no policy fields.
    func prepareChange(client: ChecklistClient, project: WatchID, archived: Bool) async {
        guard !archived, !busy, pending == nil, project == WatchID(project.project, project.project) else { return }
        cancel()
        let request = generation
        busy = true
        issue = nil
        defer { busy = false }
        do {
            let (scope, fresh, current) = try await editableRule(client, project: project, archived: archived)
            guard generation == request, !Task.isCancelled else { return }
            busy = false
            select(current == .allowed ? .ownerOnly : .allowed, current: current)
            await beginConfirmation(client: client, project: project, observed: fresh, expectedScope: scope)
        } catch {
            if generation == request, !Task.isCancelled { issue = WatchIssue(error) }
        }
    }

    private func editableRule(_ client: ChecklistClient, project: WatchID, archived: Bool) async throws
        -> (InstallationScope, WatchValue, AgentRule) {
        let scope = try await client.currentProjectScope(project.project)
        let fresh = try await client.ownerRead(["v1", "projects", project.project, "settings"], project: project.project)
        guard try await client.currentProjectScope(project.project) == scope,
              let current = AgentRule(fresh),
              WorkspaceSettingsHandoff.allowsRuleEdit(rule: current, connected: true, hasClient: true, archived: archived)
        else { throw WatchIssue.changed }
        return (scope, fresh, current)
    }

    func beginConfirmation(client: ChecklistClient, project: WatchID, observed: WatchValue,
                           expectedScope: InstallationScope? = nil) async {
        guard !busy, pending == nil, let target = choice else { return }
        busy = true
        issue = nil
        let request = generation
        defer { busy = false }
        do {
            let scope = try await client.currentProjectScope(project.project)
            guard expectedScope == nil || expectedScope == scope else { throw ClientError.stale }
            let change = try AgentRuleConfirmation(scope: scope, project: project, observed: observed, target: target)
            try await change.verify(client)
            if generation == request { confirmation = change }
        } catch { confirmation = nil; issue = WatchIssue(error) }
    }

    func confirm(client: ChecklistClient, onCommit: () -> Void) async {
        guard !busy, pending == nil, let active = confirmation else { return }
        busy = true
        confirmation = nil
        defer { busy = false }
        do {
            let result = try await active.target.save(client, project: active.project, observed: active.observed,
                                                      confirmedScope: active.scope)
            finish(result, confirmation: active, onCommit: onCommit)
        } catch { issue = WatchIssue(error) }
    }

    func reconcile(client: ChecklistClient, retryIfAbsent: Bool = false, onCommit: () -> Void) async {
        guard !busy, let active = pending else { return }
        busy = true
        issue = nil
        defer { busy = false }
        do {
            let result = try await active.reconcile(client, retryIfAbsent: retryIfAbsent)
            finish(result, confirmation: active.confirmation, onCommit: onCommit)
        } catch {
            if (try? await active.isRetired(using: client)) == true { pending = nil }
            issue = WatchIssue(error)
        }
    }

    private func finish(_ result: OwnerResult, confirmation active: AgentRuleConfirmation, onCommit: () -> Void) {
        switch result {
        case .committed:
            pending = nil
            choice = nil
            onCommit()
        case .pending(let id):
            pending = AgentRulePending(commandID: id, confirmation: active)
        }
    }
}
