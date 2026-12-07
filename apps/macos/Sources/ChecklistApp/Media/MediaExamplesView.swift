import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaExamplesView: View {
    let api: MediaClient
    let round: WatchValue
    let itemID: String

    @State private var expanded = false
    @State private var examples: [MediaRow] = []
    @State private var next: String?
    @State private var issue: String?
    @State private var selected: MediaRow?
    @State private var loading = false

    var body: some View {
        DisclosureGroup("Past approved examples", isExpanded: $expanded) {
            if let issue { MediaError(message: issue) }
            if loading { ProgressView().controlSize(.small) }
            if examples.isEmpty, !loading, issue == nil {
                Text("No past approved examples").foregroundStyle(.secondary)
            }
            ForEach(examples) { example in
                exampleRow(example)
            }
            if let next {
                Button("More examples") { loadMore(next) }.disabled(loading)
            }
        }
        .task(id: expanded) {
            if expanded { await load() }
            else { examples = []; next = nil; selected = nil; issue = nil; loading = false }
        }
        .sheet(item: $selected) { example in MediaExampleDetail(api: api, example: example.record) }
    }

    private func exampleRow(_ example: MediaRow) -> some View {
        VStack(alignment: .leading) {
            Button(example.title) { selected = example }.buttonStyle(.link)
            if let source = example.record.text("round_title", "source_name") {
                Text(source).checklistFont(.caption).foregroundStyle(.secondary)
            }
        }
    }

    private func loadMore(_ cursor: String) { Task { await load(after: cursor) } }

    private func load(after cursor: String? = nil) async {
        loading = true
        defer { if expanded { loading = false } }
        do {
            var fields: [String: WatchValue] = [
                "round_id": .string(try round.requiredText("id")), "item_id": .string(itemID), "expanded": .boolean(true),
                "examples": .object(["enabled": .boolean(true), "page_size": .integer(4)])
            ]
            fields["cursor"] = cursor.map(WatchValue.string)
            let result = try await api.query("media_approved_examples", fields)
            try Task.checkCancellation()
            guard expanded else { return }
            try install(result, append: cursor != nil)
            issue = nil
        } catch is CancellationError {} catch {
            if expanded, !Task.isCancelled { issue = ownerIssue(error) }
        }
    }

    private func install(_ result: WatchValue, append: Bool) throws {
        let rows = try result.requireArray("examples").map { try MediaRow($0, key: "decision_id") }
        guard rows.allSatisfy({ $0.record["display_only"].bool == true &&
            $0.record["grants_current_approval"].bool == false }) else { throw ClientError.invalidResponse }
        let combined = append ? examples + rows : rows
        guard Set(combined.map { $0.id.opaqueID }).count == combined.count else { throw ClientError.invalidResponse }
        examples = combined
        next = result["next_cursor"].string
    }
}

struct MediaExampleDetail: View {
    let api: MediaClient
    let example: WatchValue

    @Environment(\.dismiss) private var dismiss
    @State private var item: WatchValue?
    @State private var issue: String?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text(example.text("title") ?? "Approved example").checklistFont(.title)
            Text("Historical owner-approved example").foregroundStyle(.secondary)
            if let issue { MediaError(message: issue) }
            if let item {
                ScrollView { MediaRetainedInspection(item: item, client: api.client) }
                    .frame(maxHeight: 330)
            } else if issue == nil { ProgressView("Checking original references…") }
            Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .padding(Spacing.page).frame(width: 680)
        .task { await load() }
    }

    private func load() async {
        do {
            let source = try example.requiredText("round_id")
            let value = try await api.exact(.item(round: source, id: example.requiredText("item_id")))
            try Task.checkCancellation()
            try Self.verify(value, matches: example)
            item = value
        } catch is CancellationError {} catch { issue = ownerIssue(error) }
    }

    static func verify(_ item: WatchValue, matches example: WatchValue) throws {
        let target = item["target"]
        let decision = item["decision"]
        guard item["published"].bool == true, decision["disposition"].string == "accepted",
              try target.requiredText("id").opaqueID == example.requiredText("target_id").opaqueID,
              try decision.requiredText("id").opaqueID == example.requiredText("decision_id").opaqueID,
              try decision.requiredText("winner_id").opaqueID == example.requiredText("winner_id").opaqueID,
              try target.requiredText("review_basis_signature") == example.requiredText("review_basis_signature") else {
            throw WatchIssue.changed
        }
    }
}
