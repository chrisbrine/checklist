import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct MediaSuccessorView: View {
    let api: MediaClient
    let header: WatchValue
    let rows: [MediaRow]
    let changed: () -> Void

    @State private var title = ""
    @State private var included = Set<String>()
    @State private var carries = Set<String>()
    @State private var status = MediaCommandState()
    @State private var issue: String?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("Create a successor round").checklistFont(.title)
            TextField("New Draft round title", text: $title)
            MediaSelectionList(rows: rows, selected: $included)
            if !carryOptions.isEmpty { carryChoices }
            if let issue { MediaError(message: issue) }
            MediaCommandFeedback(status: status, recover: recover)
            Button("Create Draft successor") { Task { await create() } }.buttonStyle(.borderedProminent)
                .disabled(included.isEmpty || included.count > 200 || title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }.padding(Spacing.page).frame(width: 600)
            .disabled(status.running)
            .interactiveDismissDisabled(status.running || status.hasPending)
    }

    private var carryOptions: [MediaRow] {
        rows.filter { included.contains($0.id) && $0.record["decision_id"].string != nil &&
            !["pending", "stale"].contains($0.record["disposition"].string ?? "") }
    }

    private var carryChoices: some View {
        DisclosureGroup("Carry exact decisions") {
            carryList
        }
    }

    private var carryList: some View {
        ScrollView {
            LazyVStack(alignment: .leading) {
                ForEach(carryOptions) { row in Toggle(row.title, isOn: carry(row.id)) }
            }
        }.frame(maxHeight: 120)
    }

    private func carry(_ id: String) -> Binding<Bool> {
        Binding(get: { carries.contains(id) }, set: { value in
            if value { carries.insert(id) } else { carries.remove(id) }
        })
    }

    private func create() async {
        do {
            let round = try header.requiredText("id")
            var fields = try MediaRoundFence(header: header).manifest(idKey: "source_round_id")
            fields["title"] = .string(title.trimmingCharacters(in: .whitespacesAndNewlines))
            fields["items"] = .array(rows.filter { included.contains($0.id) }.map(entry))
            let command = MediaCommand(title: "Create successor", method: "media_round_successor", subject: round, fields: fields)
            if await status.send(command, using: api) != nil { changed() }
        } catch { issue = ownerIssue(error) }
    }

    private func recover(_ retry: Bool) {
        Task { if await status.recover(using: api, retry: retry) != nil { changed() } }
    }

    private func entry(_ row: MediaRow) -> WatchValue {
        var fields: [String: WatchValue] = ["item_id": .string(row.id)]
        if carries.contains(row.id), carryOptions.contains(where: { $0.id == row.id }) {
            fields["carry_decision_id"] = row.record["decision_id"]
        }
        return .object(fields)
    }
}
