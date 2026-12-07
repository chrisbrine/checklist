import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct CleanupReceiptsView: View {
    let client: StorageClient
    let project: String
    @State private var listing: WatchValue = .null
    @State private var receipts: [CleanupRow] = []
    @State private var selected: CleanupRow?
    @State private var error: String?
    @State private var busy = false

    var body: some View {
        Section("Cleanup receipts") {
            Button("Refresh cleanup receipts") { reload() }.disabled(busy)
            if busy { ProgressView().controlSize(.small) }
            if let error { Text(error) }
            if listing != .null, receipts.isEmpty { Text("No cleanup receipts.") }
            ForEach(receipts, content: receiptRow)
            if let cursor = listing["next_cursor"].string {
                Button("Load more receipts") { reload(after: cursor) }.disabled(busy)
            }
        }
        .sheet(item: $selected) { row in
            CleanupReceiptDetail(client: client, project: project, row: row)
        }
    }

    private func receiptRow(_ row: CleanupRow) -> some View {
        LabeledContent(row.data.text("completed_at", "created_at") ?? row.id) {
            Button("Open receipt") { selected = row }
        }
    }

    private func reload(after: String? = nil) { Task { await load(after: after) } }

    private func load(after: String?) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            let page = try await client.read("ticket_cleanup_receipts", project: project, fields: after.map { ["cursor": $0] } ?? [:])
            let existing = after == nil ? [] : receipts
            let known = Set(existing.map(\.id))
            receipts = existing + page["receipts"].array.compactMap(CleanupRow.init).filter { !known.contains($0.id) }
            listing = page
            error = nil
        } catch { self.error = storageError(error) }
    }
}

struct CleanupRow: Identifiable {
    let id: String
    let data: WatchValue

    init?(_ data: WatchValue) {
        guard let id = data["id"].string ?? data["receipt_id"].string else { return nil }
        self.id = id
        self.data = data
    }
}

private struct CleanupReceiptDetail: View {
    let client: StorageClient
    let project: String
    let row: CleanupRow
    @Environment(\.dismiss) private var dismiss
    @State private var detail: WatchValue = .null
    @State private var error: String?
    @State private var section = "items"
    @State private var items: [WatchValue] = []
    @State private var cursor: String?

    var body: some View {
        Form {
            Section("Cleanup receipt") {
                LabeledContent("Receipt", value: row.id).textSelection(.enabled)
                StorageFacts(record: detail["receipt"], fields: ["state", "status", "occurred_at", "selected_bytes", "cleared_bytes"])
                if let error { Text(error) }
            }
            results
            Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .formStyle(.grouped)
        .frame(minWidth: 620, minHeight: 440)
        .task(id: section) { await load(after: nil) }
    }

    private var results: some View {
        Section("Result") {
            Picker("Section", selection: $section) {
                Text("Items").tag("items")
                Text("Objects").tag("objects")
                Text("Source build cache").tag("source_build_cache")
            }
            ForEach(Array(items.enumerated()), id: \.offset) { _, item in
                StorageFacts(record: item, fields: ["id", "state", "reason", "logical_bytes"])
            }
            if let cursor { Button("Load more results") { reload(after: cursor) } }
        }
    }

    private func reload(after: String) { Task { await load(after: after) } }

    private func load(after: String?) async {
        let selection = section
        do {
            var query = ["receipt_id": row.id, "section": selection]
            query["cursor"] = after
            let page = try await client.read("ticket_cleanup_receipts", project: project, fields: query)
            guard !Task.isCancelled, section == selection else { return }
            detail = page
            let fresh = page[selection].array
            items = after == nil ? fresh : items + fresh
            cursor = page["next_cursor"].string
            error = nil
        } catch where !Task.isCancelled && section == selection { self.error = storageError(error) }
        catch {}
    }
}
