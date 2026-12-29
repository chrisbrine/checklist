import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct TriageStatusSheet: View {
    let group: GroupRecord
    let gateway: GroupGateway
    let refresh: () -> Void

    @State private var state: GroupMutationState
    @State private var snapshot: TriageStatusSnapshot?
    @State private var choices: [TriageStatusChoice] = []
    @State private var choice: OpaqueID?
    @State private var reason = ""
    @State private var issue: String?
    @State private var loading = true
    @State private var directions: [String: WatchValue]?
    @State private var directionIssue: String?
    @State private var directionRetry = UUID()

    package init(group: GroupRecord, gateway: GroupGateway, refresh: @escaping () -> Void) {
        self.group = group
        self.gateway = gateway
        self.refresh = refresh
        _state = State(initialValue: GroupMutationState(using: gateway, feature: "triage-status:" + group.id.id))
    }

    package var body: some View {
        GroupDialog(title: "Apply status to all members", running: state.running) {
            Text(group.title).checklistFont(.bodyStrong)
            details
            footer
        }
        .task(id: directionInput) { await readDirections() }
        .task {
            await state.restore()
            if state.pendingID == nil { await load() }
        }
    }

    private var status: TriageStatusChoice? { choices.first { $0.id == choice } }
    private var trimmedReason: String { reason.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var needsReason: Bool {
        if ["canceled", "cancelled"].contains(status?.category ?? "") { return true }
        let closes = ["done", "canceled", "cancelled", "completed"]
        return status?.category == "queued" && snapshot?.tickets.contains {
            closes.contains($0.value.text("status_category") ?? "")
        } == true
    }

    @ViewBuilder private var details: some View {
        if state.pendingID != nil {
            EmptyView()
        } else if let snapshot {
            fields(snapshot)
        } else if let issue {
            Text(issue).foregroundStyle(Color.checklistSecondaryText)
            Button("Retry member snapshot") { Task { await load() } }
        } else if loading {
            ProgressView("Loading current members and statuses")
        }
    }

    private func fields(_ snapshot: TriageStatusSnapshot) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            statusPicker
            memberPreview(snapshot.tickets)
            directionStatus
            if !memberCountAllowsApply {
                Text(GroupOperationError.message(GroupOperationError.tooManyMembers))
                    .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
            TextField(needsReason ? "Reason required" : "Reason (optional)", text: $reason, axis: .vertical)
                .lineLimit(2...4)
                .textFieldStyle(.roundedBorder)
        }
        .disabled(!state.canSubmit)
    }

    private var directionInput: DirectionInput {
        .init(status: choice, revision: snapshot?.triage.revision, retry: directionRetry)
    }

    private struct DirectionInput: Equatable {
        let status: OpaqueID?
        let revision: Int64?
        let retry: UUID
    }

    @ViewBuilder private var directionStatus: some View {
        if status?.requiresDirection == true, snapshot?.tickets.isEmpty == false, memberCountAllowsApply {
            if let directionIssue {
                Text(directionIssue).checklistFont(.caption)
                Button("Retry direction checks") { directionRetry = UUID() }
            } else if directions == nil {
                ProgressView("Checking directions for current members…").controlSize(.small)
            }
        }
    }

    private func readDirections() async {
        directions = nil
        directionIssue = nil
        guard status?.requiresDirection == true, let snapshot, memberCountAllowsApply, !snapshot.tickets.isEmpty else { return }
        let input = directionInput
        do {
            let values = try await gateway.directionCursors(for: snapshot.tickets)
            try Task.checkCancellation()
            if directionInput == input { directions = values }
        } catch {
            if !Task.isCancelled, directionInput == input { directionIssue = GroupOperationError.message(error) }
        }
    }

    private var statusPicker: some View {
        Picker("New status", selection: $choice) {
            Text("Choose status").tag(nil as OpaqueID?)
            ForEach(choices) { item in Text(item.name).tag(Optional(item.id)) }
        }
    }

    private func memberPreview(_ tickets: [GroupTicket]) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text("\(tickets.count) current members").checklistFont(.bodyStrong)
            Text("The server applies the change to every current member together.")
                .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            memberRows(tickets)
        }
    }

    private func memberRows(_ tickets: [GroupTicket]) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.compact) {
                ForEach(tickets) { ticket in Text(ticket.label).checklistFont(.body) }
            }
        }
        .frame(height: 140)
    }

    private var footer: some View {
        GroupMutationFooter(state: state, action: "Apply status",
                            valid: canApply,
                            clearDraft: false, submit: send, onCommitted: { _ in refresh() })
    }

    private var canApply: Bool {
        guard let status, let snapshot, !snapshot.tickets.isEmpty, memberCountAllowsApply else { return false }
        return (!status.requiresDirection || directions != nil) &&
            (!needsReason || !trimmedReason.isEmpty) && trimmedReason.utf8.count <= 4000
    }

    private var memberCountAllowsApply: Bool {
        (snapshot?.tickets.count ?? 0) <= TriageStatusSnapshot.commandMemberLimit
    }

    private func load() async {
        loading = true
        defer { loading = false }
        issue = nil
        do {
            async let statuses = gateway.statusChoices()
            let tickets = try await gateway.memberSummaries(of: group)
            let loaded = try TriageStatusSnapshot(triage: group, tickets: tickets)
            let options = try await statuses
            try Task.checkCancellation()
            choices = options
            snapshot = loaded
        } catch is CancellationError {
        } catch { issue = GroupOperationError.message(error) }
    }

    private func send() async -> WatchID? {
        guard canApply, let status, let snapshot else { return nil }
        let reason = trimmedReason
        let checked = directions ?? [:]
        return await state.submit { try snapshot.command(to: status, reason: reason, directions: checked) }
    }
}
