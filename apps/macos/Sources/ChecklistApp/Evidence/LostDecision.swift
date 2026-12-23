import ChecklistTransport
import Foundation

package enum MediaDecisionIssue: Error {
    case neverArrived

    /// What the owner reads while the outcome of a decision is open.
    package static let waiting = "It is not certain yet whether the server has this decision. Until it is, no other one can be sent."
}

extension OwnerResult {
    /// What became of a media decision that this Mac sent. Without a receipt it stays pending, because it can still arrive.
    ///
    /// The server takes a decision only for the exact revisions and context that it was signed for, and none of them ever comes back.
    /// So once the round or the item has moved on, a decision that the server does not hold can never arrive. Only then it leaves this Mac.
    @MainActor package static func recoverDecision(
        _ id: String, feature: DraftScope, using client: ChecklistClient, current: () async throws -> (round: WatchValue, item: WatchValue)
    ) async throws -> Self {
        let result = try await recoverFeature(id, target: feature, using: client)
        guard result.isPending, let saved = try await client.featureCommand(for: feature), saved.id.opaqueID == id.opaqueID else { return result }
        let signed = try JSONDecoder().decode(WatchValue.self, from: saved.arguments), now = try await current()
        guard hasMovedOn(now.round, now.item, since: signed) else { return result }
        // The server is asked again after these reads, because the decision itself can be what moved the item.
        guard let receipt = try await client.recoverCommand(id, retiringSuperseded: feature) else { throw MediaDecisionIssue.neverArrived }
        return try await observe(receipt, feature: feature, using: client)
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
