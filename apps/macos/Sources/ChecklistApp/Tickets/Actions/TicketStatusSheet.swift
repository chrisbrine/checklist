import ChecklistOwner
import ChecklistStyle
import ChecklistTrustedControls
import SwiftUI

package struct TicketStatusSheet: View {
    let context: TicketFormContext
    let entry: CommitEntry

    package init(context: TicketFormContext, entry: CommitEntry = .native) {
        self.context = context
        self.entry = entry
    }

    @State private var statuses: [TicketChoice] = []
    @State private var selection: TicketTransition?
    @State private var reason = ""
    @State private var readIssue: String?
    @State private var loading = true

    private var target: TicketActionTarget { context.target }

    package var body: some View {
        TicketSheetFrame(title: "Status & readiness", context: context) {
            VStack(alignment: .leading, spacing: Spacing.group) {
                availability
                editing
                if let selection { confirmation(selection) }
            }
        }
        .task(id: target.id) { await load() }
    }

    private var availability: some View {
        section("Current status") {
            Text(target.record.text("status_name", "status") ?? "Unavailable")
            statusReason
            Text(availabilityMessage).foregroundStyle(.secondary)
        }.checklistFont(.body)
    }

    @ViewBuilder private var statusReason: some View {
        let detail = target.record["status_reason"]
        if let reason = detail.text("text", "reason") ?? detail.textValue {
            Text(reason).textSelection(.enabled)
            let provenance = [detail["actor_display"].textValue, detail["at"].textValue].compactMap { $0 }
            if !provenance.isEmpty {
                Text(provenance.joined(separator: " · ")).checklistFont(.micro).foregroundStyle(.secondary)
            }
        }
    }

    private var availabilityMessage: String {
        if let unavailable = target.unavailable { return unavailable }
        if target.locked { return "Release or resolve current work before changing its status." }
        if target.superseded { return "Open the canonical ticket or reopen this ticket to resume work." }
        if target.closed { return "Reopen this ticket before picking it up again." }
        if target.record["readiness"].string == "draft" { return "Refine the brief and expected outcome before marking this ticket Ready." }
        if target.record["prerequisites_satisfied"].bool == false { return "Complete the required prerequisites before pickup." }
        if target.record["pickup_eligible"].bool == true { return "Ready for pickup." }
        return "Work, review and completion use their guarded actions."
    }

    @ViewBuilder private var editing: some View {
        if let revision = target.revision, !target.archived, !target.closed, !target.superseded {
            let draft = target.record["readiness"].string == "draft"
            let brief = target.record["brief"].string?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let readyAllowed = context.canWrite && (!draft || !brief.isEmpty)
            CommitButton(draft ? "Mark Ready" : "Mark Draft", key: "readiness-toggle", entry: entry,
                         style: (false, false, readyAllowed)) { changeReadiness(draft, revision: revision) }
        }
        if loading { ProgressView("Reading statuses…").controlSize(.small) }
        if let readIssue {
            Text(readIssue).foregroundStyle(.orange)
            Button("Retry status list") { Task { await load() } }
        }
        transitionPicker
    }

    private var transitionPicker: some View {
        Menu("Change status…") {
            ForEach(statuses) { status in
                let transition = TicketTransition.selected(status)
                Button(status.name) { choose(transition) }.disabled(!transition.allowed(target))
            }
            if TicketTransition.cancel.allowed(target) { Button("Cancel Ticket…") { choose(.cancel) } }
            if TicketTransition.reopen.allowed(target) { Button("Reopen in Queued…") { choose(.reopen) } }
        }.disabled(!context.canWrite || target.locked || target.archived)
    }

    private func choose(_ transition: TicketTransition) {
        selection = transition
        reason = ""
    }

    private func confirmation(_ transition: TicketTransition) -> some View {
        section(transition.title) {
            TextField(transition.requiresReason(target) ? "Required reason" : "Reason (optional)", text: $reason, axis: .vertical)
            let canConfirm = context.canWrite && (try? transition.command(for: target, reason: reason)) != nil
            CommitButton("Confirm status change", key: "confirm-status", entry: entry,
                         style: (true, false, canConfirm)) {
                context.run { try transition.command(for: target, reason: reason) }
            }
        }
    }

    private func changeReadiness(_ ready: Bool, revision: TicketRevision) {
        let patch: WatchValue = .object(["readiness": .string(ready ? "ready" : "draft")])
        context.run(TicketMutation(method: .edit, form: .other, revision: revision, fields: ["patch": patch]))
    }

    private func load() async {
        loading = true
        readIssue = nil
        defer { loading = false }
        do {
            let choices = try await TicketChoice.readTaxonomy(target.id, using: context.client, key: "statuses")
            guard !Task.isCancelled else { return }
            statuses = choices.filter(\.directlySelectable)
        } catch {
            if !Task.isCancelled { readIssue = TicketActionIssue.message(error) }
        }
    }
}

private extension TicketTransition {
    var title: String {
        switch self {
        case .selected(let choice): "Move to " + choice.name
        case .cancel: "Cancel ticket"
        case .reopen: "Reopen in Queued"
        }
    }
}
