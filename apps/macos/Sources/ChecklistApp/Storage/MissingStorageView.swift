import ChecklistOwner
import ChecklistTransport
import SwiftUI

struct MissingStorageView: View {
    let client: StorageClient
    let project: String
    var historical = false
    let open: (StorageLink) -> Void
    @State private var rows: [MissingStorageSelection] = []
    @State private var cursor: String?
    @State private var checked = false
    @State private var loading = false
    @State private var error: String?
    @State private var action = StorageAction()

    var body: some View {
        Section(historical ? "Catalog inspection" : "Missing managed files") {
            Button(historical ? "Check historical catalogs" : "Check required files") { reload() }.disabled(loading)
            if loading { ProgressView().controlSize(.small) }
            if let error { Text(error) }
            if checked, rows.isEmpty { Text("No issues on this page.") }
            ForEach(rows, content: issue)
            if let cursor {
                Button("Check more files") { reload(after: cursor) }.disabled(loading)
            }
            StorageActionStatus(action: action, client: client)
            if let result = action.result, result.succeeded {
                StorageFacts(record: result.data, fields: ["state", "record_id"])
                StorageFacts(record: result.data["loss"], fields: ["found_at", "last_known_sha256", "last_known_size"])
            }
        }
        .storageConfirmation(action, client: client)
        .onChange(of: action.result) { _, result in
            if result?.succeeded == true { reload() }
        }
    }

    private func issue(_ selection: MissingStorageSelection) -> some View {
        let row = selection.row
        return LabeledContent(row.family.replacingOccurrences(of: "_", with: " ").capitalized) {
            Text(row.state.capitalized).foregroundStyle(.secondary)
            if let ticket = row.data["task_id"].storageID {
                Button("Open ticket") { open(.ticket(project: project, id: ticket)) }
            }
            if row.canSettle(project: project) {
                Button(row.historical ? "Record missing catalog…" : "Record missing…") { confirmMissing(selection) }
                    .disabled(action.busy || action.pendingCommand != nil || loading)
            }
        }
    }

    private func confirmMissing(_ selection: MissingStorageSelection) {
        let path = selection.row.data["relative_path"].string ?? ""
        action.ask("Record missing file?", "Record the confirmed absence of \(path) and keep its earlier receipts.") {
            try selection.settle()
        }
    }

    private func reload(after: String? = nil) { Task { await load(after: after) } }

    private func load(after: String?) async {
        guard !loading else { return }
        loading = true
        defer { loading = false }
        do {
            let request = MissingStorageQuery(project: project, historical: historical, after: after)
            let page = try await request.load(using: client)
            try Task.checkCancellation()
            let fresh = page?.rows ?? []
            rows = after == nil || page == nil ? fresh : rows + fresh.filter { item in !rows.contains { $0.id == item.id } }
            cursor = page?.next
            checked = page != nil
            error = nil
        } catch where !Task.isCancelled {
            rows = []
            cursor = nil
            checked = false
            self.error = storageError(error)
        } catch {}
    }
}
