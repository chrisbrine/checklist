import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct MediaCommandDialog: View {
    let api: MediaClient
    let command: MediaCommand
    let committed: (WatchValue) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var status = MediaCommandState()

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text(command.title).checklistFont(.title)
            MediaCommandFeedback(status: status, recover: recover)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }.disabled(status.running)
                Button(command.title, action: send)
                .buttonStyle(.borderedProminent)
                .disabled(status.running || status.hasPending)
            }
        }
        .padding(Spacing.page)
        .frame(width: 510)
        .interactiveDismissDisabled(status.running || status.hasPending)
    }

    private func recover(_ retry: Bool) {
        Task { if let data = await status.recover(using: api, retry: retry) { committed(data) } }
    }

    private func send() {
        Task { if let data = await status.send(command, using: api) { committed(data) } }
    }
}

struct MediaCommandFeedback: View {
    let status: MediaCommandState
    let recover: (Bool) -> Void

    var body: some View {
        if let issue = status.issue { MediaError(message: issue) }
        if status.running { ProgressView().controlSize(.small) }
        if case .pending(let id) = status.receipt {
            VStack(alignment: .leading) {
                Text("Result pending").checklistFont(.bodyStrong)
                Text(id).checklistFont(.codeCaption).textSelection(.enabled)
                recoveryButtons
            }
        }
    }
    private var recoveryButtons: some View {
        HStack {
            Button("Check receipt") { recover(false) }
            Button("Retry same command") { recover(true) }
        }.disabled(status.running)
    }
}
