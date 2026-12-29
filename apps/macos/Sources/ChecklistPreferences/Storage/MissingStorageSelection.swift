import ChecklistTransport
import Foundation

package struct MissingStorageQuery: Sendable {
    package let project: String
    package let historical: Bool
    package let after: String?

    package init(project: String, historical: Bool, after: String?) {
        self.project = project
        self.historical = historical
        self.after = after
    }

    var fields: [String: String] {
        var fields = ["project_id": project, "include_global": historical ? "true" : "false"]
        fields["after"] = after
        return fields
    }

    package func load(using client: StorageClient) async throws -> MissingStoragePage? {
        let scope = try await client.scope(project: project)
        let data = try await client.optionalRead("storage_missing_list", project: project, fields: fields)
        try await client.verifyScope(scope, project: project)
        return try data.map { try MissingStoragePage($0, query: self, scope: scope) }
    }
}

package struct MissingStoragePage {
    package let rows: [MissingStorageSelection]
    package let next: String?

    init(_ data: WatchValue, query: MissingStorageQuery, scope: InstallationScope) throws {
        guard data["project_id"].string.opaqueID == query.project.opaqueID,
              case .array(let files) = data["files"] else { throw ClientError.invalidResponse }
        next = data["next_after"].storageID
        guard next == nil || next.opaqueID != query.after.opaqueID else { throw ClientError.invalidResponse }
        let observed = files.compactMap(MissingStorageRow.init)
        guard observed.count == files.count,
              Set(observed.map(\.id)).count == observed.count,
              observed.allSatisfy({ $0.belongs(to: query.project) }) else { throw ClientError.invalidResponse }
        rows = observed.filter { $0.historical == query.historical }
            .map { MissingStorageSelection(row: $0, query: query, scope: scope) }
    }
}

package struct MissingStorageSelection: Identifiable {
    package let row: MissingStorageRow
    package let query: MissingStorageQuery
    let scope: InstallationScope
    package var id: [OpaqueID] { row.id }

    package func settle() throws -> StorageIntent {
        let project = query.project
        guard row.historical == query.historical, row.canSettle(project: project),
              let path = row.data["relative_path"].storageID, let revision = row.data["revision"].integer else {
            throw ClientError.stale
        }
        let method = "storage_missing_settle"
        var fields: [String: WatchValue] = ["family": .string(row.family), "record_id": .string(row.record),
                                            "relative_path": .string(path), "expected_revision": .integer(revision)]
        if !row.historical { fields["authority_record_id"] = row.data["authority_record_id"].storageID.map(WatchValue.string) }
        return try StorageIntent(method, project: project, key: row.family + ":" + row.record, fields: fields,
                                 check: .init(path: ["v1", "queries", "storage_missing_list"], query: query.fields,
                                              field: ["files"], value: row.data, scope: scope, exactRow: true,
                                              receipt: row.historical ? .historicalLoss(.init(row: row.data)) : nil))
    }
}

package struct MissingStorageRow {
    package let data: WatchValue
    package let family: String
    package let record: String
    package let state: String
    package var id: [OpaqueID] {
        [family, record, data["relative_path"].string ?? "", data["authority_record_id"].string ?? ""].map(\.opaqueID)
    }
    package var historical: Bool { family == "historical_backup_catalog" }

    init?(_ data: WatchValue) {
        guard let family = data["family"].storageID, let record = data["record_id"].storageID,
              let state = data["state"].storageID else { return nil }
        self.data = data
        self.family = family
        self.record = record
        self.state = state
    }

    func belongs(to project: String) -> Bool {
        historical ? data["project_id"] == .null : data["project_id"].string.opaqueID == project.opaqueID
    }

    package func canSettle(project: String) -> Bool {
        guard state == "unsettled", data["relative_path"].storageID != nil,
              data["revision"].integer.map({ $0 > 0 }) == true, belongs(to: project) else { return false }
        return !historical || data["settlement_available"].bool == true
    }
}
