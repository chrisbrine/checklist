import ChecklistOwner
import ChecklistTransport
import SwiftUI

struct MissingStorageView: View {
    let client: StorageClient
    let project: String
    let open: (StorageLink) -> Void
    @State private var rows: [MissingStorageRow] = []
    @State private var cursor: String?
    @State private var checked = false
    @State private var loading = false
    @State private var error: String?
    @State private var action = StorageAction()

    var body: some View {
        Section("Missing managed files") {
            Button("Check required files") { reload() }.disabled(loading)
            if loading { ProgressView().controlSize(.small) }
            if let error { Text(error) }
            if checked, rows.isEmpty { Text("No issues on this page.") }
            ForEach(rows) { row in issue(row) }
            if let cursor {
                Button("Check more files") { reload(after: cursor) }.disabled(loading)
            }
            StorageActionStatus(action: action, client: client)
            if let result = action.result, result.succeeded {
                StorageFacts(record: result.data, fields: ["state", "record_id", "sha256", "logical_bytes"])
            }
        }
        .storageConfirmation(action, client: client)
        .onChange(of: action.result) { _, result in
            if result?.succeeded == true { reload() }
        }
    }

    private func issue(_ row: MissingStorageRow) -> some View {
        LabeledContent(row.family.replacingOccurrences(of: "_", with: " ").capitalized) {
            Text(row.state.capitalized).foregroundStyle(.secondary)
            if let ticket = row.data["task_id"].string {
                Button("Open ticket") { open(.ticket(project: project, id: ticket)) }
            }
            if row.canSettle(project: project) {
                Button("Record missing…") { confirmMissing(row) }.disabled(action.busy || action.pendingCommand != nil)
            }
        }
    }

    private func confirmMissing(_ row: MissingStorageRow) {
        action.ask("Record missing file?", "Keep the catalog record and record this exact confirmed absence.") {
            try row.settle(project: project)
        }
    }

    private func reload(after: String? = nil) { Task { await load(after: after) } }

    private func load(after: String?) async {
        guard !loading else { return }
        loading = true
        defer { loading = false }
        do {
            var fields = ["include_global": "true"]
            fields["after"] = after
            let page = try await client.read("storage_missing_list", project: project, fields: fields)
            try Task.checkCancellation()
            let fresh = page["files"].array.compactMap(MissingStorageRow.init)
            rows = after == nil ? fresh : rows + fresh
            cursor = page["next_after"].string
            checked = true
            error = nil
        } catch where !Task.isCancelled { self.error = storageError(error) }
        catch {}
    }
}

struct MissingStorageRow: Identifiable {
    let data: WatchValue
    let family: String
    let record: String
    let state: String
    var id: [String] { [family, record, data["relative_path"].string ?? "", data["authority_record_id"].string ?? ""] }

    init?(_ data: WatchValue) {
        guard let family = data["family"].string, let record = data["record_id"].string,
              let state = data["state"].string else { return nil }
        self.data = data
        self.family = family
        self.record = record
        self.state = state
    }

    func canSettle(project: String) -> Bool {
        guard state == "unsettled", data["relative_path"].string?.isEmpty == false else { return false }
        if family == "historical_backup_catalog" { return data["settlement_available"].bool == true }
        return data["project_id"].string.opaqueID == project.opaqueID
    }

    func settle(project: String) throws -> StorageIntent {
        guard canSettle(project: project), let path = data["relative_path"].string else { throw ClientError.stale }
        var fields: [String: WatchValue] = ["family": .string(family), "record_id": .string(record), "relative_path": .string(path)]
        fields["authority_record_id"] = data["authority_record_id"].string.map(WatchValue.string)
        fields["expected_revision"] = data["revision"].integer.map(WatchValue.integer)
        return try StorageIntent("storage_missing_settle", project: project, key: record, fields: fields)
    }
}
