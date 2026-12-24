import ChecklistTransport
import Foundation

package enum MediaDecisionIssue: Error, Equatable {
    case neverArrived
    case roundDeleted
    case receiptExpired

    package var message: String {
        switch self {
        case .neverArrived: "Your last decision never reached the server, and the round has changed since. Look again before you decide."
        case .roundDeleted: "The round was deleted. The server does not have your last decision."
        case .receiptExpired: "The server received your last decision, but its receipt has expired."
        }
    }

    package static let methods: Set<String> = ["media_decide", "media_adopt_suggestion"]
    package static let pendingChanged = Notification.Name("ChecklistPendingCommandsChanged")

    /// What the owner reads while the outcome of a decision is open.
    package static let waiting = "It is not certain yet whether the server has this decision. Until it is, no other one can be sent."

    @MainActor private static var endedByID: [OpaqueID: Self] = [:]
    @MainActor private static var endedOrder: [OpaqueID] = []

    @MainActor package static func ended(for id: String) -> Self? { endedByID[id.opaqueID] }

    @MainActor package static func finish(_ issue: Self, id: String, client: ChecklistClient) -> Self {
        let key = id.opaqueID
        if endedByID[key] == nil { endedOrder.append(key) }
        endedByID[key] = issue
        while endedOrder.count > 64 { endedByID.removeValue(forKey: endedOrder.removeFirst()) }
        notifyPendingChanged(client)
        return issue
    }

    @MainActor package static func notifyPendingChanged(_ client: ChecklistClient) {
        NotificationCenter.default.post(name: pendingChanged, object: client)
    }

    package static func shouldCheckReceipt(after error: any Error) -> Bool {
        switch error {
        case WatchIssue.changed, ClientError.stale, ClientError.refused(404, _), ClientError.refused(409, _), ClientError.refused(412, _):
            return true
        default:
            return false
        }
    }

    package static func stopsPendingPass(_ error: any Error) -> Bool {
        switch error {
        case is CancellationError, ClientError.offline, ClientError.pairingRequired, ClientError.revoked,
             ClientError.identityChanged, ClientError.trust, ClientError.refused(401, _), ClientError.refused(500...599, _):
            return true
        default:
            return false
        }
    }
}

extension OwnerResult {
    /// What became of a media decision that this Mac sent. Without a receipt it stays pending, because it can still arrive.
    ///
    /// The server takes a decision only for the exact revisions and context that it was signed for, and none of them ever comes back.
    /// Once the round or item has moved on, or the server itself proves the round was deleted, a decision that the server does not hold
    /// can never arrive. An authoritative 410 proves the server held the command and expired its receipt. Only then it leaves this Mac.
    @MainActor package static func recoverDecision(_ id: String, feature: DraftScope, using client: ChecklistClient) async throws -> Self {
        let result: Self
        do { result = try await recoverFeature(id, target: feature, using: client) }
        catch { try await handleDecisionError(error, id: id, feature: feature, using: client) }
        if !result.isPending {
            MediaDecisionIssue.notifyPendingChanged(client)
            return result
        }
        guard let saved = try await client.featureCommand(for: feature), saved.id.opaqueID == id.opaqueID else { return result }
        let signed = try JSONDecoder().decode(WatchValue.self, from: saved.arguments)
        guard let project = feature.projectID ?? signed["project_id"].string, let roundID = signed["round_id"].string else { return result }
        guard let issue = try await decisionTargetState(project: project, roundID: roundID, signed: signed, using: client) else { return result }
        // The server is asked again after these reads, because the decision itself can have arrived in the meantime.
        return try await confirmAbsent(id, feature: feature, issue: issue, using: client)
    }

    @MainActor package static func retryDecision(
        _ id: String, feature: DraftScope, using client: ChecklistClient, _ send: () async throws -> Self
    ) async throws -> Self {
        do {
            let result = try await send()
            if !result.isPending { MediaDecisionIssue.notifyPendingChanged(client) }
            return result
        } catch { try await handleDecisionError(error, id: id, feature: feature, using: client) }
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
        var ended: [String] = []
        for id in (try? await client.pendingCommandIDs()) ?? [] {
            guard let feature = try? await client.pendingFeature(for: id), MediaDecisionIssue.methods.contains(feature.method),
                  feature.scope.projectID.opaqueID == project.opaqueID,
                  let signed = try? JSONDecoder().decode(WatchValue.self, from: feature.arguments),
                  signed["round_id"].string.opaqueID == roundID.opaqueID else { continue }
            do { _ = try await recoverDecision(id, feature: feature.scope, using: client) }
            catch let issue as MediaDecisionIssue {
                let text = ownerIssue(issue)
                if !ended.contains(text) { ended.append(text) }
            } catch {}
        }
        return ended.isEmpty ? nil : ended.joined(separator: " ")
    }

    @MainActor private static func confirmAbsent(
        _ id: String, feature: DraftScope, issue: MediaDecisionIssue, using client: ChecklistClient
    ) async throws -> Self {
        do {
            guard let receipt = try await client.recoverCommand(id, retiringSuperseded: feature) else {
                guard await isRetired(id, feature: feature, using: client) else { throw ClientError.stale }
                throw MediaDecisionIssue.finish(issue, id: id, client: client)
            }
            let result = try await observe(receipt, feature: feature, using: client)
            if !result.isPending { MediaDecisionIssue.notifyPendingChanged(client) }
            return result
        } catch { try await handleDecisionError(error, id: id, feature: feature, using: client) }
    }

    @MainActor private static func handleDecisionError(
        _ error: any Error, id: String, feature: DraftScope, using client: ChecklistClient
    ) async throws -> Never {
        if await isRetired(id, feature: feature, using: client) {
            if case ClientError.refused(410, "COMMAND_RESULT_EXPIRED") = error {
                throw MediaDecisionIssue.finish(.receiptExpired, id: id, client: client)
            }
            if !(error is MediaDecisionIssue) { MediaDecisionIssue.notifyPendingChanged(client) }
        }
        throw error
    }

    private static func isRetired(_ id: String, feature: DraftScope, using client: ChecklistClient) async -> Bool {
        do { return try await client.featureCommand(for: feature)?.id.opaqueID != id.opaqueID }
        catch { return false }
    }

    private static func decisionTargetState(
        project: String, roundID: String, signed: WatchValue, using client: ChecklistClient
    ) async throws -> MediaDecisionIssue? {
        guard let round = try await mediaReadOrAbsent("media_round_header", project: project, fields: ["round_id": roundID], using: client) else {
            return .roundDeleted
        }
        let itemID = signed["items"].array.first?["item_id"].string
        let item: WatchValue
        if let itemID {
            item = (try? await mediaReadOrAbsent("media_item_get", project: project, fields: ["round_id": roundID, "item_id": itemID], using: client)) ?? .null
        } else {
            item = .null
        }
        return hasMovedOn(round, item, since: signed) ? .neverArrived : nil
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
