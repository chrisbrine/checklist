import ChecklistOwner
import ChecklistTransport
import Foundation

public struct MediaReservedChunk: Equatable, Sendable {
    public let projectID: String
    public let operationID: String
    public let chunkID: String
    public let commandID: String

    package func send(using client: ChecklistClient) async throws {
        let api = MediaClient(client: client, project: projectID)
        let receipt = try await client.sendReservedMediaChunk(project: projectID, operation: operationID,
                                                               chunk: chunkID, commandID: commandID) {
            let operation = try await api.query("media_bulk_get", ["operation_id": .string(operationID)])
            guard operation["project_id"].string.opaqueID == projectID.opaqueID,
                  operation["id"].string.opaqueID == operationID.opaqueID,
                  try MediaBulkPlan(operation: operation).unsent(in: projectID).contains(self) else {
                throw WatchIssue.changed
            }
        }
        guard receipt.terminal, ["committed", "succeeded"].contains(receipt.outcome) else {
            throw ClientError.outcomeUnknown(commandID)
        }
    }
}

struct MediaBulkPlan {
    let operation: WatchValue

    var id: String { operation["id"].string ?? "" }
    var unresolved: [String] { ids("failed_item_ids") + ids("uncommitted_item_ids") }
    var counts: WatchValue { operation["counts"] }

    func unsent(in project: String) throws -> [MediaReservedChunk] {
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

    func retrySelection(from candidates: [WatchValue]) throws -> [WatchValue] {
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
