import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaBulkView: View {
    @Environment(\.mediaDecisionDrafts) private var drafts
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
    @State private var preview: MediaBulkPreview?
    @State private var noSelection = false
    @State private var shownDrafts: [OpaqueID: WatchValue] = [:]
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
            if noSelection { Text("No items to preview").foregroundStyle(.secondary) }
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
            guard !path.isEmpty, path.allSatisfy({ $0["field_id"].string != nil && $0["value"] != .null })
            else { return nil }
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
                ForEach([MediaDisposition.accepted, .needsLook, .changesRequested, .excluded]) {
                    Text(mediaTitle($0.id)).tag($0)
                }
            }
            TextField("Decision note", text: $note, axis: .vertical)
        }
    }

    private var canPreview: Bool {
        let chosen = switch mode { case .explicit: !selection.isEmpty; case .group: !groupID.isEmpty; case .all: true }
        return chosen && ([.accepted, .needsLook].contains(disposition) ||
            !note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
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

    private func send(_ shown: MediaBulkPreview) { Task { await prepare(shown) } }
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
        noSelection = false
        defer { busy = false }
        do {
            let local = try await readDrafts()
            let query = try query(explicit: mode == .explicit ? selection.sorted() : nil, drafts: local)
            guard let snapshot = try await query.read() else { noSelection = true; return }
            try Task.checkCancellation()
            let choice = MediaBulkChoice(disposition: disposition, note: note,
                                         undecidedOnly: mode != .explicit && options.disposition.isEmpty)
            preview = try MediaBulkPreview(snapshot: snapshot, query: query, choice: choice, drafts: local)
            shownDrafts = query.selectedDrafts(local, snapshot: snapshot)
        } catch is CancellationError {} catch { issue = ownerIssue(error) }
    }

    private func readDrafts() async throws -> [OpaqueID: WatchValue] {
        try await drafts?.read(api.client, .init(api.project, header.requiredText("id"))) ?? [:]
    }

    private func query(explicit: [String]?, drafts: [OpaqueID: WatchValue]) throws -> MediaBulkSelection {
        try .init(api: api, round: header.requiredText("id"), list: options.list, explicit: explicit, filter: filter(drafts))
    }

    private func filter(_ drafts: [OpaqueID: WatchValue]) -> WatchValue {
        var result = options.filter(noteItems: MediaListOptions.notedItems(drafts)).fields
        if mode == .group, let group = groups.first(where: { $0.id == groupID }) {
            let fields = group.record["group_path"].array.compactMap { field -> (String, WatchValue)? in
                guard let id = field["field_id"].string else { return nil }
                return (id, field["value"])
            }
            result["metadata"] = .object(Dictionary(fields, uniquingKeysWith: { first, _ in first }))
        }
        return .object(result)
    }

    private func prepare(_ shown: MediaBulkPreview) async {
        do { await store(try shown.arguments, snapshot: shown.snapshot, query: shown.query, local: shownDrafts) }
        catch { issue = ownerIssue(error) }
    }

    private func prepareRetry(_ prior: MediaBulkPlan) async {
        do {
            let local = try await readDrafts()
            let query = try query(explicit: prior.unresolved, drafts: local)
            guard let shown = try await query.read() else { noSelection = true; return }
            let candidates = try shown.requireArray("entries").filter {
                !MediaListOptions.hasNote($0["item_id"].string.opaqueID.flatMap { local[$0] } ?? .null)
            }
            let entries = try prior.retrySelection(from: candidates)
            guard !entries.isEmpty else { throw WatchIssue.changed }
            var fields = try MediaBulkPreview.fence(shown).merging(prior.operation["action"].fields) { _, action in action }
            fields["items"] = .array(entries)
            if entries.count == prior.unresolved.count { fields["supersedes_operation_id"] = .string(prior.id) }
            await store(fields, snapshot: shown, query: query, local: query.selectedDrafts(local, snapshot: shown))
        } catch { issue = ownerIssue(error) }
    }

    private func store(
        _ fields: [String: WatchValue], snapshot: WatchValue, query: MediaBulkSelection, local: [OpaqueID: WatchValue]
    ) async {
        let reader = drafts?.read
        let command = MediaCommand(title: "Prepare group decision", method: "media_bulk_prepare",
                                   subject: query.round, fields: fields) {
            try await query.revalidate(snapshot, local: local, drafts: reader)
        }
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

private extension MediaBulkView {
    func confirmation(_ shown: MediaBulkPreview) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("\(shown.items.count) items · \(mediaTitle(shown.choice.disposition.id))").checklistFont(.sectionTitle)
            if !shown.choice.note.isEmpty { Text(shown.choice.note).textSelection(.enabled) }
            omissions(shown)
            List(shown.rows) { Text($0.title) }
                .frame(height: 180)
            HStack {
                Button("Back") { preview = nil }.disabled(status.hasPending)
                Button("Prepare operation") { send(shown) }.buttonStyle(.borderedProminent)
                    .disabled(status.hasPending || shown.items.isEmpty)
            }.disabled(status.running)
        }
    }

    func omissions(_ shown: MediaBulkPreview) -> some View {
        VStack(alignment: .leading) {
            ForEach(MediaBulkOmission.allCases, id: \.self) { reason in
                if let count = shown.omissions[reason], count > 0 { Text("\(count) \(reason.rawValue)") }
            }
            if shown.agentChanges > 0 { Text("\(shown.agentChanges) with a Changes requested suggestion") }
        }.checklistFont(.caption).foregroundStyle(.secondary)
    }
}

private enum MediaBulkMode: String, CaseIterable, Identifiable {
    case explicit = "Selected items", group = "Group", all = "All matching"
    var id: String { rawValue }
}
