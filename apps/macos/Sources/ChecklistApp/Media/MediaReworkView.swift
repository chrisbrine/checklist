import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaReworkView: View {
    let api: MediaClient
    let header: WatchValue
    let rows: [MediaRow]
    let changed: () -> Void

    @State private var selected = Set<String>()
    @State private var epicID = ""
    @State private var epics: [MediaRow] = []
    @State private var cursor: String?
    @State private var preview: WatchValue?
    @State private var issue: String?
    @State private var working = false
    @State private var status = MediaCommandState()

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("Create rework tickets").checklistFont(.title)
            if let issue { MediaError(message: issue) }
            if let preview { confirmation(preview) } else { setup }
            MediaCommandFeedback(status: status, recover: recover)
        }.padding(Spacing.page).frame(width: 620)
            .task { await loadEpics() }
            .interactiveDismissDisabled(working || status.running || status.hasPending)
    }

    private var setup: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            MediaSelectionList(rows: rows.filter { $0.record["disposition"].string == "changes_requested" },
                               selected: $selected)
            Picker("Epic", selection: $epicID) {
                Text("Choose an Epic").tag("")
                ForEach(epics) { Text($0.record.text("name", "title") ?? $0.id).tag($0.id) }
            }
            if let cursor { Button("More Epics") { loadMore(cursor) } }
            Button("Preview rework tickets") { Task { await prepare() } }
                .disabled(selected.isEmpty || selected.count > 200 || epicID.isEmpty)
        }.disabled(working)
    }

    private func confirmation(_ reply: WatchValue) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            List(reply["items"].array.compactMap { try? MediaRow($0, key: "item_id") }) { row in
                Text("\(row.title) · \(row.record["action"].string == "reuse" ? "Reuse ticket" : "New Draft")")
            }.frame(height: 180)
            HStack {
                Button("Back") { preview = nil }
                Button("Create or reuse these tickets") { create(reply) }
                    .buttonStyle(.borderedProminent)
            }.disabled(status.running || status.hasPending)
        }
    }

    private func loadMore(_ cursor: String) { Task { await loadEpics(after: cursor) } }
    private func create(_ reply: WatchValue) { Task { await execute(reply) } }

    private func prepare() async {
        working = true
        issue = nil
        defer { working = false }
        do {
            let round = try header.requiredText("id")
            let response = try await api.query("media_rework_preview", [
                "round_id": .string(round), "epic_id": .string(epicID),
                "items": .array(selected.sorted().map { .object(["item_id": .string($0)]) })
            ])
            try Task.checkCancellation()
            try validate(response, round: round)
            preview = response
        } catch { issue = ownerIssue(error) }
    }

    private func validate(_ response: WatchValue, round: String) throws {
        let ids = try response.requireArray("items").map { try $0.requiredText("item_id").opaqueID }
        guard ids.count == selected.count, Set(ids) == Set(selected.map(\.opaqueID)),
              response["round_id"].string.opaqueID == round.opaqueID,
              response["epic_id"].string.opaqueID == epicID.opaqueID else { throw WatchIssue.changed }
    }

    private func execute(_ response: WatchValue) async {
        do {
            let round = try response.requiredText("round_id")
            try validate(response, round: header.requiredText("id"))
            let names = ["round_id", "expected_revision", "observed_context_token", "manifest_id", "manifest_digest",
                         "epic_id", "preview_digest"]
            var fields = response.fields.filter { names.contains($0.key) }
            fields["items"] = .array(try response.requireArray("items").map { row in
                .object(row.fields.filter { ["item_id", "decision_id", "expected_revision"].contains($0.key) })
            })
            let command = MediaCommand(title: "Create rework tickets", method: "media_rework_create", subject: round, fields: fields)
            if await status.send(command, using: api) != nil { changed() }
        } catch { issue = ownerIssue(error) }
    }

    private func loadEpics(after cursor: String? = nil) async {
        working = true
        defer { working = false }
        do {
            var args = [URLQueryItem(name: "limit", value: "40")]
            if let cursor { args.append(.init(name: "cursor", value: cursor)) }
            let response = try await api.client.ownerRead(["v1", "projects", api.project, "epics"],
                                                          project: api.project, arguments: args)
            try Task.checkCancellation()
            epics += response["groups"].array.filter { $0["archived"].bool != true }.compactMap { try? MediaRow($0) }
            self.cursor = response["next_cursor"].string
        } catch is CancellationError {} catch { issue = ownerIssue(error) }
    }

    private func recover(_ retry: Bool) {
        Task { if await status.recover(using: api, retry: retry) != nil { changed() } }
    }
}

struct MediaSelectionList: View {
    let rows: [MediaRow]
    @Binding var selected: Set<String>

    var body: some View {
        List(selection: $selected) {
            ForEach(rows) { row in Text(row.title).tag(row.id) }
        }
        .frame(height: 185)
        .accessibilityLabel("Select media items")
        .overlay {
            if rows.isEmpty { Text("No eligible items in this list").foregroundStyle(.secondary) }
        }
    }
}
