import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaBulkView: View {
    let api: MediaClient
    let header: WatchValue
    let rows: [MediaRow]
    let options: MediaListOptions
    let changed: () -> Void

    @State private var selection = Set<String>()
    @State private var mode = MediaBulkMode.explicit
    @State private var groupID = ""
    @State private var disposition = MediaDisposition.needsLook
    @State private var note = ""
    @State private var issue: String?
    @State private var preview: WatchValue?
    @State private var operation: MediaBulkPlan?
    @State private var operationID = ""
    @State private var busy = false
    @State private var status = MediaCommandState()

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("Group decisions").checklistFont(.title)
            if let issue { MediaError(message: issue) }
            if let operation { receipts(operation) }
            else if let preview { confirmation(preview) }
            else { controls }
            MediaCommandFeedback(status: status, recover: recover)
            if busy { ProgressView().controlSize(.small) }
            Button("Done", action: changed).disabled(busy || status.running || status.hasPending)
        }.padding(Spacing.page).frame(width: 630)
    }

    private var controls: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Picker("Selection", selection: $mode) {
                ForEach(MediaBulkMode.allCases) { Text($0.rawValue).tag($0) }
            }.pickerStyle(.segmented)
            if mode == .explicit { explicitRows }
            if mode == .group { groupPicker }
            actionFields
            Button("Preview exact selection") { Task { await readPreview() } }.disabled(!canPreview)
            HStack {
                TextField("Saved bulk operation ID", text: $operationID)
                Button("Resume saved operation", action: reload)
                    .disabled(UUID(uuidString: operationID) == nil)
            }
        }.disabled(busy || status.running || status.hasPending)
    }

    private var explicitRows: some View {
        ScrollView {
            LazyVStack(alignment: .leading) {
                ForEach(rows) { row in Toggle(row.title, isOn: includes(row.id)) }
            }
        }.frame(height: 150)
    }

    private var groupPicker: some View {
        Picker("Group", selection: $groupID) {
            Text("Choose a displayed group").tag("")
            ForEach(groups) { Text($0.title).tag($0.id) }
        }
    }

    private var groups: [MediaRow] {
        var seen = Set<String>()
        return rows.compactMap { row in
            let path = row.record["group_path"].array
            guard !path.isEmpty else { return nil }
            let name = path.compactMap { $0["value"].display }.joined(separator: " › ")
            let id = mediaJSON(.array(path.map { .array([$0["field_id"], $0["value"]]) }))
            return seen.insert(id).inserted ? try? MediaRow(.object([
                "id": .string(id), "title": .string(name), "group_path": .array(path)
            ])) : nil
        }
    }

    private var actionFields: some View {
        VStack(alignment: .leading) {
            Picker("Decision", selection: $disposition) {
                ForEach([MediaDisposition.needsLook, .changesRequested, .excluded]) {
                    Text(mediaTitle($0.id)).tag($0)
                }
            }
            TextField("Decision note", text: $note, axis: .vertical)
        }
    }

    private var canPreview: Bool {
        let chosen = switch mode { case .explicit: !selection.isEmpty; case .group: !groupID.isEmpty; case .all: true }
        return chosen && (disposition == .needsLook || !note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
    }

    private func confirmation(_ shown: WatchValue) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("\(shown["entries"].array.count) items · \(mediaTitle(disposition.id))").checklistFont(.sectionTitle)
            if !note.isEmpty { Text(note).textSelection(.enabled) }
            List(shown["entries"].array.compactMap { try? MediaRow($0, key: "item_id") }) { Text($0.title) }
                .frame(height: 180)
            HStack {
                Button("Back") { preview = nil }.disabled(status.hasPending)
                Button("Prepare operation") { send(shown) }.buttonStyle(.borderedProminent)
                    .disabled(status.hasPending || shown["entries"].array.isEmpty)
            }.disabled(status.running)
        }
    }

    private func receipts(_ plan: MediaBulkPlan) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text(plan.id).checklistFont(.codeCaption).textSelection(.enabled)
            Text(["selected", "committed", "failed", "uncommitted", "superseded"].map {
                "\(mediaTitle($0)) \(plan.counts[$0].display ?? "0")"
            }.joined(separator: " · ")).checklistFont(.caption)
            ForEach(plan.operation["chunk_results"].array.compactMap { try? MediaRow($0) }) { chunk in
                Text(chunk.record["receipt"]["error"].text("code") ?? mediaTitle(chunk.record.text("state") ?? "Unknown"))
                    .checklistFont(.caption)
            }
            operationControls(plan)
        }
    }

    private func operationControls(_ plan: MediaBulkPlan) -> some View {
        VStack(alignment: .leading) {
            if api.sendChunk == nil {
                Text("This client needs reserved command support to send the prepared chunks.")
                    .foregroundStyle(.secondary)
            }
            HStack {
                Button("Refresh receipt", action: reload)
                Button("Send unsent chunks", action: applyUnsent).disabled(api.sendChunk == nil)
                Button("Prepare failed-only retry") { retryFailed(plan) }
                    .disabled(plan.unresolved.isEmpty || plan.counts["uncommitted"].integer != 0)
            }.disabled(busy || status.running || status.hasPending)
        }
    }

    private func send(_ shown: WatchValue) { Task { await prepare(shown) } }
    private func reload() { Task { await resume() } }
    private func applyUnsent() { Task { await apply() } }
    private func retryFailed(_ plan: MediaBulkPlan) { Task { await prepareRetry(plan) } }

    private func includes(_ id: String) -> Binding<Bool> {
        Binding(get: { selection.contains(id) }, set: { selected in
            if selected { selection.insert(id) } else { selection.remove(id) }
        })
    }

    private func readPreview() async {
        busy = true
        issue = nil
        defer { busy = false }
        do {
            let exact = try await fetchSelection(explicit: mode == .explicit ? selection.sorted() : nil)
            guard !Task.isCancelled, !exact["entries"].array.isEmpty else { throw ClientError.invalidResponse }
            preview = exact
        } catch MediaBulkPending.selection { issue = MediaBulkPending.selection.errorDescription }
        catch { issue = ownerIssue(error) }
    }

    private func fetchSelection(explicit: [String]?) async throws -> WatchValue {
        try await MediaBulkSelection(api: api, header: header, list: options.list).read(
            explicit: explicit, filter: filter()
        )
    }

    private func filter() -> WatchValue {
        var result = options.filter.fields
        if mode == .group, let group = groups.first(where: { $0.id == groupID }) {
            let fields = group.record["group_path"].array.compactMap { field -> (String, WatchValue)? in
                guard let id = field["field_id"].string else { return nil }
                return (id, field["value"])
            }
            result["metadata"] = .object(Dictionary(fields, uniquingKeysWith: { first, _ in first }))
        }
        return .object(result)
    }

    private func prepare(_ shown: WatchValue) async {
        do {
            var fields = try fence(shown)
            fields["items"] = .array(try shown.requireArray("entries").map(MediaBulkPlan.entry))
            fields["disposition"] = .string(disposition.id)
            let reason = note.trimmingCharacters(in: .whitespacesAndNewlines)
            if !reason.isEmpty { fields["note"] = .string(reason) }
            await store(fields)
        } catch { issue = ownerIssue(error) }
    }

    private func prepareRetry(_ prior: MediaBulkPlan) async {
        do {
            let shown = try await fetchSelection(explicit: prior.unresolved)
            let entries = try prior.retrySelection(from: shown.requireArray("entries"))
            guard !entries.isEmpty else { throw WatchIssue.changed }
            var fields = try fence(shown).merging(prior.operation["action"].fields) { _, action in action }
            fields["items"] = .array(entries)
            if entries.count == prior.unresolved.count { fields["supersedes_operation_id"] = .string(prior.id) }
            await store(fields)
        } catch { issue = ownerIssue(error) }
    }

    private func fence(_ shown: WatchValue) throws -> [String: WatchValue] {
        let round = try shown.requiredText("round_id")
        guard round.opaqueID == header["id"].string.opaqueID else { throw WatchIssue.changed }
        return ["round_id": .string(round), "expected_revision": .integer(try shown.requiredRevision("expected_revision")),
                "observed_context_token": .string(try shown.requiredText("observed_context_token")),
                "manifest_id": .string(try shown.requiredText("manifest_id")),
                "manifest_digest": .string(try shown.requiredText("manifest_digest"))]
    }

    private func store(_ fields: [String: WatchValue]) async {
        guard let round = fields["round_id"]?.string else { return }
        let command = MediaCommand(title: "Prepare group decision", method: "media_bulk_prepare", subject: round, fields: fields)
        if let data = await status.send(command, using: api) { install(data) }
    }

    private func recover(_ retry: Bool) {
        Task { if let data = await status.recover(using: api, retry: retry) { install(data) } }
    }

    private func resume() async {
        busy = true
        defer { busy = false }
        do { install(try await lookup()) }
        catch { issue = ownerIssue(error) }
    }

    private func lookup() async throws -> WatchValue {
        guard UUID(uuidString: operationID) != nil else { throw ClientError.invalidRequest }
        return try await api.query("media_bulk_get", ["operation_id": .string(operationID)])
    }

    private func install(_ data: WatchValue) {
        guard data["project_id"].string.opaqueID == api.project.opaqueID,
              data["round_id"].string.opaqueID == header["id"].string.opaqueID,
              let id = data["id"].string, UUID(uuidString: id) != nil else {
            issue = ownerIssue(WatchIssue.changed)
            return
        }
        operationID = id
        operation = MediaBulkPlan(operation: data)
        issue = nil
    }

    private func apply() async {
        guard let sendChunk = api.sendChunk else { return }
        busy = true
        defer { busy = false }
        do {
            let data = try await lookup()
            install(data)
            guard operation?.operation == data else { return }
            for chunk in try MediaBulkPlan(operation: data).unsent(in: api.project) {
                try Task.checkCancellation()
                try await sendChunk(chunk)
                install(try await lookup())
            }
        } catch {
            let failure = ownerIssue(error)
            if let current = try? await lookup() { install(current) }
            issue = failure
        }
    }
}

private enum MediaBulkMode: String, CaseIterable, Identifiable {
    case explicit = "Selected items", group = "Group", all = "All matching"
    var id: String { rawValue }
}

enum MediaBulkPending: LocalizedError {
    case selection
    var errorDescription: String? { "The server does not provide the group and filter selection read." }
}
