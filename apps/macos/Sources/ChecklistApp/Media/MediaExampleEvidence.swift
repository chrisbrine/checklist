import ChecklistOwner
import ChecklistTransport
import Foundation

struct MediaExampleEvidence: OwnerInspectionTarget {
    let name: String
    let sha256: String?
    let inlineText: String?
    let original: MediaExampleOriginal?

    var comparisonOnly: Bool { true }
    var objectVersion: Int64? { original?.version }

    func readOriginal(using client: ChecklistClient) async throws -> EvidenceFile {
        guard let original else { throw WatchIssue.unsupported }
        return try await original.read(using: client)
    }

    static func inspect(_ item: WatchValue, example: WatchValue, displayRound: String) throws -> [Self] {
        try verify(item, matches: example)
        let address = try MediaExampleAddress(project: item.requiredText("project_id"), round: displayRound,
            target: example.requiredText("target_id"), decision: example.requiredText("decision_id"))
        let winner = item["candidates"].array.filter { $0["id"].string.opaqueID == example["winner_id"].string.opaqueID }
        let slots = try example.requireArray("slots")
        guard example["display_only"].bool == true, example["grants_current_approval"].bool == false,
              displayRound.opaqueID != example["round_id"].string.opaqueID,
              winner.count == 1, winner[0]["slots"] == .array(slots),
              item["round_id"].string.opaqueID == example["round_id"].string.opaqueID,
              item["id"].string.opaqueID == example["item_id"].string.opaqueID else { throw WatchIssue.changed }
        let shown = try slots.compactMap { try evidence($0, item: item, example: example, address: address) }
        var seen = Set<Self>()
        return shown.filter { seen.insert($0).inserted }
    }

    static func verify(_ item: WatchValue, matches example: WatchValue) throws {
        let target = item["target"]
        let decision = item["decision"]
        guard item["published"].bool == true, decision["disposition"].string == "accepted",
              try target.requiredText("id").opaqueID == example.requiredText("target_id").opaqueID,
              try decision.requiredText("id").opaqueID == example.requiredText("decision_id").opaqueID,
              try decision.requiredText("winner_id").opaqueID == example.requiredText("winner_id").opaqueID,
              try target.requiredText("review_basis_signature") == example.requiredText("review_basis_signature") else {
            throw WatchIssue.changed
        }
    }

    private static func evidence(
        _ slot: WatchValue, item: WatchValue, example: WatchValue, address: MediaExampleAddress
    ) throws -> Self? {
        let id = try slot.requiredText("slot_id")
        if let reference = slot["object_id"].string {
            let rows = example["original_references"].array.filter {
                $0["slot_id"].string.opaqueID == id.opaqueID && $0["reference_id"].string.opaqueID == reference.opaqueID
            }
            guard rows.count == 1, rows[0]["sha256"] == slot["sha256"], rows[0]["size"] == slot["size"]
            else { throw WatchIssue.changed }
            let original = item["originals"].array.filter { $0["reference_id"].string.opaqueID == reference.opaqueID }
            guard original.count == 1 else { throw WatchIssue.changed }
            let file = try MediaExampleOriginal(address: address, reference: reference, slot: slot, original: original[0])
            return .init(name: file.name, sha256: file.digest, inlineText: nil, original: file)
        }
        guard let value = slot["text"].string else { return nil }
        let rows = item["inline_evidence"].array.filter {
            $0["candidate_id"].string.opaqueID == example["winner_id"].string.opaqueID && $0["slot_id"].string.opaqueID == id.opaqueID
        }
        let digest = Data(value.utf8).ownerDigest
        guard rows.count == 1, rows[0]["kind"].string == "inline", rows[0]["sha256"].string == digest,
              rows[0]["target_id"].string.opaqueID == address.target.opaqueID,
              rows[0]["target_revision"].integer == item["target"]["revision"].integer,
              rows[0]["size"].integer == Int64(value.utf8.count) else { throw WatchIssue.changed }
        return .init(name: id, sha256: digest, inlineText: value, original: nil)
    }
}
