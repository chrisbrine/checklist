import ChecklistOwner
import ChecklistStyle
import SwiftUI

package struct GroupLifecycleDialog: View {
    let group: GroupRecord
    let gateway: GroupGateway
    let finish: Bool
    let refresh: () -> Void

    @State private var state: GroupMutationState
    @State private var reason = ""

    package init(group: GroupRecord, gateway: GroupGateway, finish: Bool, refresh: @escaping () -> Void) {
        self.group = group
        self.gateway = gateway
        self.finish = finish
        self.refresh = refresh
        let action = finish ? "finish" : "archive"
        _state = State(initialValue: GroupMutationState(using: gateway, feature: action + ":" + group.id.id))
    }

    private var title: String {
        if finish { return "Finish orchestration" }
        return (group.archived ? "Restore " : "Archive ") + group.kind.title
    }

    package var body: some View {
        GroupDialog(title: title, running: state.running) {
            Text(group.title).checklistFont(.bodyStrong)
            fields
            GroupMutationFooter(state: state, action: title, valid: valid,
                                clearDraft: false, submit: send, onCommitted: { _ in refresh() })
        }
        .task { await state.restore() }
    }

    @ViewBuilder private var fields: some View {
        if finish {
            Text("The current orchestration ends. Member tickets keep their claims and statuses.")
                .checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
            TextField("Reason", text: $reason, axis: .vertical)
                .lineLimit(2...5)
                .textFieldStyle(.roundedBorder)
                .disabled(!state.canSubmit)
        } else if group.kind == .triage {
            Text("Members keep their ticket status and claims. Fixed batches and history are preserved.")
                .checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
            ScrollView {
                TriageCurrentMembers(id: group.id, record: group.value, client: gateway.client, onOpen: nil)
            }
            .frame(maxHeight: 220)
        } else if !group.archived {
            Text("Move or archive all current tickets before archiving this Epic.")
                .checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
        }
    }

    private var valid: Bool {
        !finish || !reason.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private func send() async -> WatchID? {
        let entered = reason
        return await state.submit {
            if finish { try GroupCommand.finish(group, reason: entered) }
            else { try GroupCommand.archive(group) }
        }
    }
}
