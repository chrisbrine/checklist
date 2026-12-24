import ChecklistTransport
import Foundation

extension OwnerResult {
    private struct ActiveRecovery {
        weak var client: ChecklistClient?
        let task: Task<OwnerResult, any Error>
    }

    @MainActor private static var activeRecoveries: [OpaqueID: ActiveRecovery] = [:]

    /// What became of a media decision that this Mac sent. Without a receipt it stays pending, because it can still arrive.
    ///
    /// The server takes a decision only for the exact revisions and context that it was signed for, and none of them ever comes back.
    /// Once the round or item has moved on, or the server itself proves the round was deleted, a decision that the server does not hold
    /// can never arrive. An authoritative 410 proves the server held the command and expired its receipt. Only then it leaves this Mac.
    @MainActor package static func recoverDecision(_ id: String, feature: DraftScope, using client: ChecklistClient) async throws -> Self {
        if let ended = MediaDecisionIssue.ended(for: id) { throw ended }
        let key = id.opaqueID
        if let existing = activeRecoveries[key], existing.client === client { return try await existing.task.value }
        let task = Task { @MainActor in try await runRecoverDecision(id, feature: feature, using: client) }
        activeRecoveries[key] = .init(client: client, task: task)
        defer { if activeRecoveries[key]?.client === client { activeRecoveries[key] = nil } }
        return try await task.value
    }

    @MainActor private static func runRecoverDecision(_ id: String, feature: DraftScope, using client: ChecklistClient) async throws -> Self {
        let savedBefore = try? await client.featureCommand(for: feature)
        let signedBefore = savedBefore.flatMap { $0.id.opaqueID == id.opaqueID ? try? JSONDecoder().decode(WatchValue.self, from: $0.arguments) : nil }
        let roundBefore = signedBefore.flatMap { roundScope(feature: feature, signed: $0) }
        let result: Self
        do { result = try await recoverFeature(id, target: feature, using: client) }
        catch { try await handleDecisionError(error, id: id, feature: feature, round: roundBefore, using: client) }
        if !result.isPending {
            MediaDecisionIssue.notifyPendingChanged(client)
            return result
        }
        guard let saved = try await client.featureCommand(for: feature), saved.id.opaqueID == id.opaqueID else { return result }
        let signed = try JSONDecoder().decode(WatchValue.self, from: saved.arguments)
        guard let round = roundScope(feature: feature, signed: signed) else { return result }
        guard let issue = try await decisionTargetState(round: round, signed: signed, using: client) else { return result }
        // The server is asked again after these reads, because the decision itself can have arrived in the meantime.
        return try await confirmAbsent(id, feature: feature, round: round, issue: issue, using: client)
    }

    @MainActor package static func retryDecision(
        _ id: String, feature: DraftScope, using client: ChecklistClient, _ send: () async throws -> Self
    ) async throws -> Self {
        if let ended = MediaDecisionIssue.ended(for: id) { throw ended }
        let saved = try? await client.featureCommand(for: feature)
        let round = saved.flatMap { $0.id.opaqueID == id.opaqueID ? (try? JSONDecoder().decode(WatchValue.self, from: $0.arguments)) : nil }
            .flatMap { roundScope(feature: feature, signed: $0) }
        do {
            let result = try await send()
            if !result.isPending { MediaDecisionIssue.notifyPendingChanged(client) }
            return result
        } catch { try await handleDecisionError(error, id: id, feature: feature, round: round, using: client) }
    }

    @MainActor package static func reconcilePending(using client: ChecklistClient) async -> (count: Int, notice: String?, changed: Bool) {
        var ended: [String] = []
        var changed = false
        for id in (try? await client.pendingCommandIDs(awaitingReceiptOnly: true)) ?? [] {
            do {
                if try await reconcilePendingCommand(id, using: client) { changed = true }
            } catch let issue as MediaDecisionIssue {
                let text = issue.message
                if !ended.contains(text) { ended.append(text) }
                changed = true
            } catch ClientError.refused(410, _) {
                continue
            } catch {
                if MediaDecisionIssue.stopsPendingPass(error) { break }
            }
        }
        let count = (try? await client.pendingCommandIDs(awaitingReceiptOnly: true).count) ?? 0
        return (count, ended.isEmpty ? nil : ended.joined(separator: " "), changed)
    }

    @MainActor package static func reconcilePendingCommand(_ id: String, using client: ChecklistClient) async throws -> Bool {
        if let feature = try await client.pendingFeature(for: id), MediaDecisionIssue.methods.contains(feature.method) {
            let result = try await recoverDecision(id, feature: feature.scope, using: client)
            return !result.isPending
        }
        return try await client.recoverCommand(id)?.terminal == true
    }

    @MainActor package static func reconcileMissingRound(project: String, roundID: String, using client: ChecklistClient) async -> String? {
        for id in (try? await client.pendingCommandIDs()) ?? [] {
            guard let feature = try? await client.pendingFeature(for: id), MediaDecisionIssue.methods.contains(feature.method),
                  feature.scope.projectID.opaqueID == project.opaqueID,
                  let signed = try? JSONDecoder().decode(WatchValue.self, from: feature.arguments),
                  signed["round_id"].string.opaqueID == roundID.opaqueID else { continue }
            _ = try? await recoverDecision(id, feature: feature.scope, using: client)
        }
        return MediaDecisionIssue.roundNotice(project: project, roundID: roundID, client: client)
    }

    @MainActor private static func confirmAbsent(
        _ id: String, feature: DraftScope, round: MediaDecisionRound, issue: MediaDecisionIssue, using client: ChecklistClient
    ) async throws -> Self {
        do {
            guard let receipt = try await client.recoverCommand(id, retiringSuperseded: feature) else {
                guard await isRetired(id, feature: feature, using: client) else { throw ClientError.stale }
                throw MediaDecisionIssue.finish(issue, id: id, round: round, client: client)
            }
            let result = try await observe(receipt, feature: feature, using: client)
            if !result.isPending { MediaDecisionIssue.notifyPendingChanged(client) }
            return result
        } catch { try await handleDecisionError(error, id: id, feature: feature, round: round, using: client) }
    }

    @MainActor private static func handleDecisionError(
        _ error: any Error, id: String, feature: DraftScope, round: MediaDecisionRound?, using client: ChecklistClient
    ) async throws -> Never {
        if let ended = MediaDecisionIssue.ended(for: id) { throw ended }
        if await client.retiredExpiredCommand(id) {
            throw MediaDecisionIssue.finish(.receiptExpired, id: id, round: round, client: client)
        }
        if await isRetired(id, feature: feature, using: client) {
            if let ended = MediaDecisionIssue.ended(for: id) { throw ended }
            if !(error is MediaDecisionIssue) { MediaDecisionIssue.notifyPendingChanged(client) }
        }
        throw error
    }

    private static func roundScope(feature: DraftScope, signed: WatchValue) -> MediaDecisionRound? {
        guard let project = feature.projectID ?? signed["project_id"].string, let roundID = signed["round_id"].string else { return nil }
        return .init(project: project, roundID: roundID)
    }

    private static func isRetired(_ id: String, feature: DraftScope, using client: ChecklistClient) async -> Bool {
        do { return try await client.featureCommand(for: feature)?.id.opaqueID != id.opaqueID }
        catch { return false }
    }

    private static func decisionTargetState(
        round: MediaDecisionRound, signed: WatchValue, using client: ChecklistClient
    ) async throws -> MediaDecisionIssue? {
        let project = round.project.rawValue, roundID = round.roundID.rawValue
        guard let header = try await mediaReadOrAbsent("media_round_header", project: project, fields: ["round_id": roundID], using: client) else {
            return .roundDeleted
        }
        let itemID = signed["items"].array.first?["item_id"].string
        let item: WatchValue
        if let itemID {
            item = (try? await mediaReadOrAbsent("media_item_get", project: project, fields: ["round_id": roundID, "item_id": itemID], using: client)) ?? .null
        } else {
            item = .null
        }
        return hasMovedOn(header, item, since: signed) ? .neverArrived : nil
    }

    private static func mediaReadOrAbsent(
        _ method: String, project: String, fields: [String: String], using client: ChecklistClient
    ) async throws -> WatchValue? {
        let args = fields.merging(["project_id": project]) { _, project in project }
            .sorted(by: { $0.key < $1.key }).map(URLQueryItem.init)
        while true {
            do {
                let query = ProjectionQuery(["v1", "queries", method], arguments: args, projectID: project,
                                            scopeGeneration: UUID().uuidString, reusable: false)
                return try await client.readOrAbsent(query)?.decode(WatchValue.self)
            } catch is CancellationError where !Task.isCancelled { continue }
        }
    }

    private static func hasMovedOn(_ round: WatchValue, _ item: WatchValue, since signed: WatchValue) -> Bool {
        guard round["id"].string.opaqueID == signed["round_id"].string.opaqueID, let context = round["observed_context_token"].string else { return false }
        return context != signed["observed_context_token"].string || isLater(round, than: signed) ||
            signed["items"].array.contains { $0["item_id"].string.opaqueID == item["id"].string.opaqueID && isLater(item, than: $0) }
    }

    private static func isLater(_ record: WatchValue, than signed: WatchValue) -> Bool {
        guard let now = record["revision"].integer, let before = signed["expected_revision"].integer else { return false }
        return now > before
    }
}
