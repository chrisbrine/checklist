import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct GroupMembershipSheet: View {
    let group: GroupRecord
    let gateway: GroupGateway
    let movingOut: Bool
    let refresh: () -> Void

    @State private var state: GroupMutationState
    @State private var change = TriageMembershipChange.add
    @State private var selected: GroupTicket?
    @State private var movingTicket: GroupTicket?
    @State private var prepared: PreparedMembership?
    @State private var preparing = false

    package init(group: GroupRecord, gateway: GroupGateway, movingOut: Bool, refresh: @escaping () -> Void) {
        self.group = group
        self.gateway = gateway
        self.movingOut = movingOut
        self.refresh = refresh
        let action = movingOut ? "move-out" : "members"
        _state = State(initialValue: GroupMutationState(using: gateway, feature: action + ":" + group.id.id))
    }

    package var body: some View {
        if let movingTicket {
            TicketPrimaryEpicSheet(ticket: movingTicket, gateway: gateway, refresh: refresh)
        } else {
            GroupDialog(title: title, running: state.running || preparing) {
                Text(group.title).checklistFont(.bodyStrong)
                contents
                footer
            }
            .task { await state.restore() }
        }
    }

    private var title: String {
        if group.kind == .triage { return "Manage Triage members" }
        return movingOut ? "Move tickets out of this Epic" : "Move tickets into this Epic"
    }

    @ViewBuilder private var contents: some View {
        if state.pendingID != nil {
            EmptyView()
        } else if let prepared {
            Text(prepared.ticket.label).checklistFont(.bodyStrong)
            Text(prepared.confirmation).checklistFont(.callout)
            Button("Choose another ticket") { self.prepared = nil }.disabled(state.running)
        } else {
            selectionFields
        }
    }

    @ViewBuilder private var selectionFields: some View {
        if group.kind == .triage {
            Picker("Membership", selection: $change) {
                ForEach(TriageMembershipChange.allCases) { Text($0.title).tag($0) }
            }
            .pickerStyle(.segmented)
            .disabled(preparing || state.running)
            .onChange(of: change) { _, _ in selected = nil }
        }
        GroupTicketPicker(gateway: gateway, scope: pickerScope, selection: $selected)
            .id(pickerIdentity)
            .disabled(preparing || state.running)
    }

    private var pickerIdentity: String { movingOut ? "move-out" : change.rawValue }

    private var pickerScope: GroupTicketPicker.Scope {
        if movingOut || group.kind == .triage && change == .remove { return .init(group: group) }
        return .init(excluded: (try? group.memberIDs()) ?? [])
    }

    @ViewBuilder private var footer: some View {
        if state.pendingID != nil || prepared != nil {
            GroupMutationFooter(state: state, action: prepared?.title ?? "Apply", valid: prepared != nil,
                                clearDraft: false, submit: commit, onCommitted: { _ in refresh() })
        } else {
            GroupMutationFooter(state: state, action: movingOut ? "Choose replacement Epic" : "Review change",
                                valid: selected != nil && !preparing, clearDraft: false,
                                submit: prepare, onCommitted: { _ in })
        }
    }

    private func prepare() async -> WatchID? {
        guard state.canSubmit, !preparing, let selected else { return nil }
        if movingOut {
            if selected.epic == group.id { movingTicket = selected }
            else { state.report(ClientError.stale) }
            return nil
        }
        preparing = true
        defer { preparing = false }
        do {
            if group.kind == .epic {
                prepared = try await epicMove(selected)
            } else {
                prepared = try triageChange(selected)
            }
        } catch { state.report(error) }
        return nil
    }

    private func epicMove(_ ticket: GroupTicket) async throws -> PreparedMembership {
        let source: GroupRecord?
        if let epic = ticket.epic { source = try await gateway.group(.epic, epic.id) }
        else { source = nil }
        return try PreparedMembership.move(ticket, from: source, to: group)
    }

    private func triageChange(_ ticket: GroupTicket) throws -> PreparedMembership {
        let command = try GroupCommand.membership(change, ticket: ticket, triage: group)
        let confirmation = change == .add
            ? "This ticket moves from any prior Triage. Its Epic and active claim stay in place."
            : "This ticket leaves the Triage. Its Epic and active claim stay in place."
        let title = change == .add ? "Add to Triage" : "Remove from Triage"
        return PreparedMembership(ticket: ticket, title: title, confirmation: confirmation, command: command)
    }

    private func commit() async -> WatchID? {
        guard let prepared else { return nil }
        return await state.submit { prepared.command }
    }
}

package struct PreparedMembership {
    package let ticket: GroupTicket
    package let title: String
    package let confirmation: String
    package let command: GroupCommand

    package static func move(_ ticket: GroupTicket, from source: GroupRecord?, to destination: GroupRecord) throws -> Self {
        let command = try GroupCommand.move(ticket, from: source, to: destination)
        let confirmation = if let source {
            "Move from \(source.title) to \(destination.title). The ticket keeps its Triage."
        } else {
            "Assign \(destination.title) as the ticket’s primary Epic."
        }
        return Self(ticket: ticket, title: "Move ticket", confirmation: confirmation, command: command)
    }
}
