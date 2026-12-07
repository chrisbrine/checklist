import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct GroupActionStrip: View {
    let kind: ChecklistGroupKind
    let id: WatchID
    let record: WatchValue
    let client: ChecklistClient
    let refresh: () -> Void

    @State private var dialog: GroupActionDialog?

    package init(kind: ChecklistGroupKind, id: WatchID, record: WatchValue,
                 client: ChecklistClient, refresh: @escaping () -> Void) {
        self.kind = kind
        self.id = id
        self.record = record
        self.client = client
        self.refresh = refresh
    }

    package var body: some View {
        if let group = try? GroupRecord(kind: kind, id: id, value: record) {
            VStack(alignment: .leading, spacing: Spacing.control) {
                if kind == .triage {
                    TriageOrchestrationControls(group: group, gateway: GroupGateway(client: client, project: id.project))
                }
                buttons(group)
            }
            .sheet(item: $dialog) { selection in sheet(selection, group: group) }
        }
    }

    private func buttons(_ group: GroupRecord) -> some View {
        HStack {
            Button("Edit \(kind.title)", systemImage: "pencil") { dialog = .edit }
            Menu("Manage", systemImage: "ellipsis.circle") {
                Button(group.archived ? "Restore \(kind.title)…" : "Archive \(kind.title)…") { dialog = .archive }
                    .disabled(!group.archived && group.orchestrated)
                if !group.archived { activeChoices(group) }
            }
        }
        .buttonStyle(.bordered)
    }

    @ViewBuilder private func activeChoices(_ group: GroupRecord) -> some View {
        if group.kind == .epic {
            Button("Move tickets here…") { dialog = .members }
            Button("Move tickets out…") { dialog = .removeEpicMember }
        } else {
            Button("Manage members…") { dialog = .members }
            Button("Apply status to all members…") { dialog = .status }
            if group.orchestrated {
                Button("Finish orchestration…") { dialog = .finish }
            }
        }
    }

    @ViewBuilder private func sheet(_ selection: GroupActionDialog, group: GroupRecord) -> some View {
        let gateway = GroupGateway(client: client, project: id.project)
        switch selection {
        case .edit:
            GroupTextSheet(kind: kind, gateway: gateway, group: group, onCommitted: { _ in refresh() })
        case .archive, .finish:
            GroupLifecycleDialog(group: group, gateway: gateway, finish: selection == .finish, refresh: refresh)
        case .members:
            GroupMembershipSheet(group: group, gateway: gateway, movingOut: false, refresh: refresh)
        case .removeEpicMember:
            GroupMembershipSheet(group: group, gateway: gateway, movingOut: true, refresh: refresh)
        case .status:
            TriageStatusSheet(group: group, gateway: gateway, refresh: refresh)
        }
    }
}

private enum GroupActionDialog: String, Identifiable {
    case edit, archive, finish, members, removeEpicMember, status
    var id: String { rawValue }
}
