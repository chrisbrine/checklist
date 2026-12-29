import ChecklistOwner
import ChecklistTransport
import Foundation

public struct MediaReservedChunk: Equatable, Sendable {
    public let projectID: String
    public let operationID: String
    public let chunkID: String
    public let commandID: String
    package func send(using client: ChecklistClient, verify: @Sendable () async throws -> Void = {}) async throws {
        let api = MediaClient(client: client, project: projectID)
        let receipt = try await client.sendReservedMediaChunk(project: projectID, operation: operationID,
                                                               chunk: chunkID, commandID: commandID) {
            try await verify()
            let operation = try await api.query("media_bulk_get", ["operation_id": .string(operationID)])
            guard operation["project_id"].string.opaqueID == projectID.opaqueID,
                  operation["id"].string.opaqueID == operationID.opaqueID,
                  try MediaBulkPlan(operation: operation).unsent(in: projectID).contains(self) else {
                throw WatchIssue.changed
            }
            try await verify()
        }
        guard receipt.terminal, ["committed", "succeeded"].contains(receipt.outcome) else {
            throw ClientError.outcomeUnknown(commandID)
        }
    }
}

package struct MediaBulkPlan {
    let operation: WatchValue
    package init(operation: WatchValue) { self.operation = operation }
    var id: String { operation["id"].string ?? "" }
    package var unresolved: [String] { ids("failed_item_ids") + ids("uncommitted_item_ids") }
    var counts: WatchValue { operation["counts"] }
    package var retryBlocked: String? {
        if counts["uncommitted"].integer != 0 { return "Send the unsent chunks first." }
        return unresolved.isEmpty ? "No item failed, so there is nothing to retry." : nil
    }
    package func unsent(in project: String) throws -> [MediaReservedChunk] {
        let operationID = try operation.requiredText("id")
        let chunks = try operation.requireArray("chunk_results")
        return try chunks.filter { $0["state"].string == "uncommitted" }.map { row in
            let id = try row.requiredText("id")
            let commandID = try row.requiredText("command_id")
            guard UUID(uuidString: id) != nil, UUID(uuidString: commandID) != nil else {
                throw ClientError.invalidResponse
            }
            return .init(projectID: project, operationID: operationID, chunkID: id, commandID: commandID)
        }
    }
    package func retrySelection(from candidates: [WatchValue]) throws -> [WatchValue] {
        let oldItems = try operation.requireArray("selection")
        let old = try Dictionary(oldItems.map { row in (try row.requiredText("item_id").opaqueID, row) },
                                 uniquingKeysWith: { _, _ in throw ClientError.invalidResponse })
        let pending = Set(unresolved.map(\.opaqueID))
        return try candidates.compactMap { candidate in
            let key = try candidate.requiredText("item_id").opaqueID
            guard pending.contains(key), let prior = old[key],
                  prior["target_id"] == candidate["target_id"],
                  prior["review_basis_signature"] == candidate["review_basis_signature"] else { return nil }
            let disposition = candidate["disposition"].string
            guard disposition == "pending" || disposition == "stale" ||
                    candidate["expected_revision"] == prior["expected_revision"] else { return nil }
            var entry = try Self.entry(candidate).fields
            for field in ["winner_id", "none_fit"] { entry[field] = prior.fields[field] }
            return .object(entry)
        }
    }
    static func entry(_ row: WatchValue) throws -> WatchValue {
        let item = try row.requiredText("item_id")
        let target = try row.requiredText("target_id")
        let revision = try row.requiredRevision("expected_revision")
        let basis = try row.requiredText("review_basis_signature")
        return .object(["item_id": .string(item), "target_id": .string(target),
                        "expected_revision": .integer(revision), "review_basis_signature": .string(basis)])
    }
    private func ids(_ key: String) -> [String] { operation[key].array.compactMap(\.string) }
}

package struct MediaBulkChoice {
    let disposition: MediaDisposition
    let note: String
    let undecidedOnly: Bool
    package init(disposition: MediaDisposition, note: String, undecidedOnly: Bool) {
        self.disposition = disposition; self.note = note; self.undecidedOnly = undecidedOnly
    }
}

package struct MediaBulkPreview {
    let snapshot: WatchValue
    let query: MediaBulkSelection
    let choice: MediaBulkChoice
    package let items: [WatchValue]
    package let rows: [MediaRow]
    package let omissions: [MediaBulkOmission: Int64]
    package let skipped: [MediaBulkOmission: [String]]
    package let agentChanges: Int
    package var omitted: Int64 { omissions.values.reduce(0, +) }
    var blocked: String? { items.isEmpty ? "No item in this selection can take this decision." : nil }
    package init(snapshot: WatchValue, query: MediaBulkSelection, choice: MediaBulkChoice,
         drafts: [OpaqueID: WatchValue] = [:], open: Set<OpaqueID> = []) throws {
        self.snapshot = snapshot
        self.query = query
        self.choice = choice
        var entries: [WatchValue] = []
        var shown: [MediaRow] = []
        var leftOut: [MediaBulkOmission: Int64] = [.unpublished: snapshot["unpublished"].integer ?? 0]
        var excluded: [MediaBulkOmission: [String]] = [:]
        var changes = 0
        for row in try snapshot.requireArray("entries") {
            let id = try row.requiredText("item_id")
            let draft = drafts[id.opaqueID] ?? .null
            switch open.contains(id.opaqueID) ? .failure(.openDecision) : Self.entry(row, draft: draft, choice: choice) {
            case .failure(let reason):
                leftOut[reason, default: 0] += 1
                excluded[reason, default: []].append(row.text("title") ?? id)
            case .success(let entry):
                entries.append(try .object(MediaBulkPlan.entry(row).fields.merging(entry) { _, value in value }))
                shown.append(try MediaRow(row, key: "item_id"))
                if choice.disposition != .changesRequested, row["agent_suggestions"].array.contains(.string("changes_requested")) {
                    changes += 1
                }
            }
        }
        items = entries
        rows = shown
        omissions = leftOut
        skipped = excluded
        agentChanges = changes
    }
    package var arguments: [String: WatchValue] {
        get throws {
            var fields = try Self.fence(snapshot)
            fields["items"] = .array(items)
            fields["disposition"] = .string(choice.disposition.id)
            let note = choice.note.trimmingCharacters(in: .whitespacesAndNewlines)
            if !note.isEmpty { fields["note"] = .string(note) }
            return fields
        }
    }
    package static func fence(_ shown: WatchValue) throws -> [String: WatchValue] {
        guard shown["state"].string == "open", shown["context_attention"].bool != true else { throw WatchIssue.changed }
        return ["round_id": .string(try shown.requiredText("round_id")),
                "expected_revision": .integer(try shown.requiredRevision("expected_revision")),
                "observed_context_token": .string(try shown.requiredText("observed_context_token")),
                "manifest_id": .string(try shown.requiredText("manifest_id")),
                "manifest_digest": .string(try shown.requiredText("manifest_digest"))]
    }
    private static func entry(_ row: WatchValue, draft: WatchValue, choice: MediaBulkChoice)
        -> Result<[String: WatchValue], MediaBulkOmission> {
        let disposition = row["disposition"].string
        if disposition == choice.disposition.id { return .failure(.sameDecision) }
        if choice.undecidedOnly, !["pending", "stale"].contains(disposition ?? "") { return .failure(.otherDecision) }
        if draft["note"].string?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false { return .failure(.unsentNote) }
        let candidates = row["candidate_ids"].array
        if choice.disposition == .accepted {
            guard let winner = winner(row, draft: draft, candidates: candidates) else { return .failure(.needsTake) }
            return .success(["winner_id": winner])
        }
        return .success(choice.disposition == .changesRequested && candidates.count > 1 ? ["none_fit": .boolean(true)] : [:])
    }
    private static func winner(_ row: WatchValue, draft: WatchValue, candidates: [WatchValue]) -> WatchValue? {
        if candidates.count == 1 { return candidates[0].string?.isEmpty == false ? candidates[0] : nil }
        let chosen = draft["winner_id"]
        guard draft["target_id"] == row["target_id"], draft["review_basis_signature"] == row["review_basis_signature"],
              chosen.string?.isEmpty == false, candidates.contains(chosen) else { return nil }
        return chosen
    }
}

package enum MediaBulkOmission: String, CaseIterable, Error {
    case unpublished = "unpublished"
    case sameDecision = "already have this decision"
    case otherDecision = "already have another decision"
    case unsentNote = "have an unsent note"
    case openDecision = "have a decision that is not settled"
    case needsTake = "need an exact take choice"
}
