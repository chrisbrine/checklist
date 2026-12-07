import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct MediaCreateRound: View {
    let api: MediaClient
    let typeID: String
    let committed: (String) -> Void

    var body: some View {
        MediaNamedRecordEditor(api: api, title: "New draft round", method: "media_round_create",
                               subject: typeID, fields: ["type_id": .string(typeID)], committed: committed)
    }
}

struct MediaNamedRecordEditor: View {
    let api: MediaClient
    let title: String
    let method: String
    let subject: String
    let fields: [String: WatchValue]
    let committed: (String) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var status = MediaCommandState()
    @State private var issue: String?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text(title).checklistFont(.title)
            TextField("Name", text: $name).disabled(status.running || status.hasPending)
            if let issue { MediaError(message: issue) }
            MediaCommandFeedback(status: status, recover: recover)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }.disabled(status.running)
                Button("Create", action: send).buttonStyle(.borderedProminent)
                    .disabled(trimmedName.isEmpty || status.running || status.hasPending)
            }
        }
        .padding(Spacing.page)
        .frame(width: 480)
        .interactiveDismissDisabled(status.running || status.hasPending)
    }

    private var trimmedName: String { name.trimmingCharacters(in: .whitespacesAndNewlines) }

    private func send() { Task { await create() } }

    private func recover(_ retry: Bool) {
        Task { complete(await status.recover(using: api, retry: retry)) }
    }

    private func create() async {
        let body = fields.merging(["title": .string(trimmedName)]) { _, name in name }
        complete(await status.send(.init(title: title, method: method, subject: subject, fields: body), using: api))
    }

    private func complete(_ data: WatchValue?) {
        guard let data else { return }
        guard let id = data["id"].string else { issue = "The server returned no record ID."; return }
        committed(id)
    }
}
