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
    @State private var read = UUID()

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
            else { clear() }
        }
        .sheet(item: $selected) { example in
            if let displayRound = round["id"].string {
                MediaExampleDetail(api: api, example: example.record, displayRound: displayRound)
            }
        }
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
        let stamp = UUID()
        read = stamp
        loading = true
        defer { if read == stamp { loading = false } }
        do {
            var fields: [String: WatchValue] = [
                "round_id": .string(try round.requiredText("id")), "item_id": .string(itemID), "expanded": .boolean(true),
                "examples": .object(["enabled": .boolean(true), "page_size": .integer(4)])
            ]
            fields["cursor"] = cursor.map(WatchValue.string)
            let result = try await api.query("media_approved_examples", fields)
            try Task.checkCancellation()
            guard expanded, read == stamp else { return }
            try install(result, append: cursor != nil)
            issue = nil
        } catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            if expanded, read == stamp { await load() }
        } catch is CancellationError {} catch {
            guard expanded, read == stamp, !Task.isCancelled else { return }
            if (error as? ClientError)?.isUnavailableProjection == true { clear() }
            else { issue = ownerIssue(error) }
        }
    }

    private func install(_ result: WatchValue, append: Bool) throws {
        let rows = try result.requireArray("examples").map { try MediaRow($0, key: "decision_id") }
        guard rows.allSatisfy({ $0.record["display_only"].bool == true &&
            $0.record["grants_current_approval"].bool == false }) else { throw ClientError.invalidResponse }
        let combined = append ? examples + rows : rows
        let cursor = result["next_cursor"].string
        guard Set(combined.map { $0.id.opaqueID }).count == combined.count,
              result["has_more"].bool == (cursor?.isEmpty == false),
              !append || cursor == nil || cursor.opaqueID != next.opaqueID else { throw ClientError.invalidResponse }
        examples = combined
        next = cursor
    }

    private func clear() {
        read = UUID()
        examples = []
        next = nil
        selected = nil
        issue = nil
        loading = false
    }
}

struct MediaExampleDetail: View {
    let api: MediaClient
    let example: WatchValue
    let displayRound: String

    @Environment(\.dismiss) private var dismiss
    @State private var evidence: [MediaExampleEvidence]?
    @State private var inspected = Set<MediaExampleEvidence>()
    @State private var issue: String?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text(example.text("title") ?? "Approved example").checklistFont(.title)
            Text("Historical owner-approved example").foregroundStyle(.secondary)
            if let issue { MediaError(message: issue) }
            if let evidence { inspection(evidence) }
            else if issue == nil { ProgressView("Checking original references…") }
            Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .padding(Spacing.page).frame(width: 680)
        .task { await load() }
    }

    private func inspection(_ evidence: [MediaExampleEvidence]) -> some View {
        ScrollView {
            if evidence.isEmpty { Text("No originals available").foregroundStyle(.secondary) }
            else { OwnerInspectionView(targets: evidence, client: api.client, inspected: $inspected, optionalReader: true) }
        }.frame(maxHeight: 330)
    }

    private func load() async {
        do {
            let source = try example.requiredText("round_id")
            let value = try await api.exact(.item(round: source, id: example.requiredText("item_id")))
            try Task.checkCancellation()
            evidence = try MediaExampleEvidence.inspect(value, example: example, displayRound: displayRound)
        } catch is CancellationError {} catch {
            if (error as? ClientError)?.isUnavailableProjection == true { evidence = [] }
            else { issue = ownerIssue(error) }
        }
    }
}
