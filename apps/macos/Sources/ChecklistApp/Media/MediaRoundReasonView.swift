import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaRoundReasonView: View {
    let api: MediaClient
    let header: WatchValue
    let deleting: Bool
    let committed: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var reason = ""
    @State private var status = MediaCommandState()
    @State private var issue: String?
    @State private var deletion: WatchValue?

    var body: some View {
        if let deletion {
            MediaResultReceipt(data: deletion, title: "Round deletion receipt", dismiss: committed)
        } else {
            editor
        }
    }

    private var editor: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text(title).checklistFont(.title)
            Text(header.text("title") ?? "Selected round")
            TextField("Reason", text: $reason, axis: .vertical).disabled(status.running || status.hasPending)
            if let issue { MediaError(message: issue) }
            MediaCommandFeedback(status: status, recover: recover)
            HStack {
                Button("Back", role: .cancel) { dismiss() }.disabled(status.running)
                Spacer()
                Button(title, role: .destructive, action: send).buttonStyle(.borderedProminent)
                    .disabled(trimmed.isEmpty || status.running || status.hasPending)
            }
        }
        .padding(Spacing.page).frame(width: 530)
        .interactiveDismissDisabled(status.running || status.hasPending)
    }

    private var title: String { deleting ? "Delete round" : "Cancel round" }
    private var trimmed: String { reason.trimmingCharacters(in: .whitespacesAndNewlines) }

    private func send() { Task { await execute() } }

    private func execute() async {
        do {
            var fields = try MediaRoundFence(header: header).revision()
            fields["reason"] = .string(trimmed)
            let command = MediaCommand(title: title, method: deleting ? "media_round_delete" : "media_round_cancel",
                                       subject: try header.requiredText("id"), fields: fields)
            if let receipt = await status.send(command, using: api) { await finish(receipt) }
        } catch { issue = ownerIssue(error) }
    }

    private func recover(_ retry: Bool) {
        Task { if let receipt = await status.recover(using: api, retry: retry) { await finish(receipt) } }
    }

    private func finish(_ receipt: WatchValue) async {
        if deleting {
            do {
                let round = try header.requiredText("id")
                deletion = try await api.query("media_round_deletion_get", ["round_id": .string(round)])
            } catch {
                deletion = receipt
            }
        } else { committed() }
    }
}
