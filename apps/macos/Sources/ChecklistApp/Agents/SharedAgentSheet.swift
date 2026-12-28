import ChecklistOverview
import ChecklistTransport
import ChecklistWorkspacePages
import SwiftUI

struct SharedAgentSheet: View {
    let target: WorkspaceAgentSheet
    let refresh: () -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        Group {
            if let row = target.current {
                content(row)
            } else {
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction).padding()
            }
        }
        .onChange(of: target.current == nil) { _, revoked in if revoked { dismiss() } }
    }

    @ViewBuilder private func content(_ row: WatchRow) -> some View {
        switch target.destination {
        case .note(let recipient, let ticket, let groups):
            AgentNoteView(client: target.client, recipient: recipient, projects: [row], prefill: ticket,
                          initialProject: row.id.project, groups: groups, didSend: refresh)
        case .computer(let action):
            AgentComputerActionSheet(target: action, committed: refresh)
        case .rename(let rename):
            WorkspaceRenameView(rename: rename, changed: refresh)
        }
    }
}
