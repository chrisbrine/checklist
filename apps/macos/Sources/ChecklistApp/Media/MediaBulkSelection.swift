import ChecklistOwner
import ChecklistTransport
import Foundation

package struct MediaBulkSelection: Sendable {
    let api: MediaClient
    let round: String
    let list: WatchValue
    let explicit: [String]?
    let filter: WatchValue
    package init(api: MediaClient, round: String, list: WatchValue, explicit: [String]?, filter: WatchValue) {
        self.api = api; self.round = round; self.list = list; self.explicit = explicit; self.filter = filter
    }
    package func read() async throws -> WatchValue? {
        var fields: [String: WatchValue] = ["round_id": .string(round), "list": list]
        if let explicit { fields["item_ids"] = .array(explicit.map(WatchValue.string)) }
        else { fields["filter"] = filter }
        let value: WatchValue
        do { value = try await api.query("media_bulk_selection", fields) }
        catch ClientError.refused(404, nil) { return try await fallback() }
        catch ClientError.refused(501, _) { return try await fallback() }
        return try validated(value)
    }
    func revalidate(_ shown: WatchValue, local: [OpaqueID: WatchValue] = [:], drafts: MediaDecisionDraftRead? = nil) async throws {
        guard try await read() == shown else { throw WatchIssue.changed }
        let current = try await drafts?(api.client, .init(api.project, round)) ?? [:]
        guard selectedDrafts(current, snapshot: shown) == local else { throw WatchIssue.changed }
    }
    func selectedDrafts(_ drafts: [OpaqueID: WatchValue], snapshot: WatchValue) -> [OpaqueID: WatchValue] {
        if explicit == nil, filter["has_note"].bool == true { return drafts }
        let ids = Set(snapshot["entries"].array.compactMap { $0["item_id"].string.opaqueID })
        return drafts.filter { ids.contains($0.key) }
    }
    private func validated(_ value: WatchValue) throws -> WatchValue {
        let entries = try value.requireArray("entries")
        let ids = try entries.map { try MediaBulkPlan.entry($0).requiredText("item_id").opaqueID }
        let seen = Set(ids)
        guard value["round_id"].string.opaqueID == round.opaqueID else { throw WatchIssue.changed }
        guard seen.count == ids.count, value["selected_count"].integer == Int64(ids.count),
              let unpublished = value["unpublished"].integer, unpublished >= 0 else { throw ClientError.invalidResponse }
        if let explicit {
            let chosen = Set(explicit.map(\.opaqueID))
            guard chosen.count == explicit.count, seen.isSubset(of: chosen),
                  Int64(ids.count) == Int64(chosen.count) - unpublished else { throw WatchIssue.changed }
        }
        return value
    }
    private func fallback() async throws -> WatchValue? {
        guard let explicit else { return nil }
        let current = try await api.exact(.roundHeader(round))
        var fields = try MediaRoundFence(header: current).manifest()
        var entries: [WatchValue] = []
        for id in explicit {
            try Task.checkCancellation()
            let item = try await api.exact(.item(round: round, id: id))
            if item["published"].bool == true { entries.append(Self.entry(item)) }
        }
        fields["entries"] = .array(entries)
        fields["selected_count"] = .integer(Int64(entries.count))
        fields["unpublished"] = .integer(Int64(explicit.count - entries.count))
        fields["state"] = current["state"]
        fields["context_attention"] = .boolean(!current["attention"].array.isEmpty)
        return try validated(.object(fields))
    }
    private static func entry(_ item: WatchValue) -> WatchValue {
        .object([
            "item_id": item["id"], "expected_revision": item["revision"], "target_id": item["target"]["id"],
            "review_basis_signature": item["target"]["review_basis_signature"], "title": item["target"]["title"],
            "disposition": item["disposition"], "candidate_ids": item["target"]["candidate_ids"],
        ])
    }
}
