import ChecklistOwner
import ChecklistTransport
import Foundation

struct MediaBulkSelection {
    let api: MediaClient
    let header: WatchValue
    let list: WatchValue

    func read(explicit: [String]?, filter: WatchValue) async throws -> WatchValue {
        var fields: [String: WatchValue] = [
            "round_id": .string(try header.requiredText("id")), "list": list
        ]
        if let explicit { fields["item_ids"] = .array(explicit.map(WatchValue.string)) }
        else { fields["filter"] = filter }
        do { return try await api.query("media_bulk_selection", fields) }
        catch ClientError.refused(404, _) {
            guard let explicit else { throw MediaBulkPending.selection }
            return try await exactItems(explicit)
        }
    }

    private func exactItems(_ ids: [String]) async throws -> WatchValue {
        let current = try await api.exact(.roundHeader(header.requiredText("id")))
        var fields = try MediaRoundFence(header: current).manifest()
        var entries: [WatchValue] = []
        for id in ids {
            try Task.checkCancellation()
            let item = try await api.exact(.item(round: current.requiredText("id"), id: id))
            guard item["published"].bool == true else { throw WatchIssue.changed }
            entries.append(.object([
                "item_id": item["id"], "expected_revision": item["revision"], "target_id": item["target"]["id"],
                "review_basis_signature": item["target"]["review_basis_signature"],
                "title": item["target"]["title"], "disposition": item["disposition"]
            ]))
        }
        fields["entries"] = .array(entries)
        return .object(fields)
    }
}
