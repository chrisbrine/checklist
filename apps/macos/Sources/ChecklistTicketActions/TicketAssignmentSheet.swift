import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

package struct TicketAssignmentSheet: View {
    let context: TicketFormContext
    let entry: CommitEntry

    @State private var draft: TicketAssignmentDraft?
    @State private var workers: TicketWorkers?
    @State private var loading = true
    @State private var issue: String?
    @State private var journal = TicketDraftJournal()

    package init(context: TicketFormContext, entry: CommitEntry = .native) {
        self.context = context
        self.entry = entry
    }

    package var body: some View {
        TicketSheetFrame(title: "Planned assignment", context: context) { fields }
        .task(id: context.target.id) { await load() }
        .onChange(of: draft) { prior, latest in stage(prior: prior, latest: latest) }
    }

    private var fields: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text("Choose who should handle this ticket. Assignment plans future work.")
                .checklistFont(.micro).foregroundStyle(.secondary)
            currentAssignment
            if let value = draft { form(binding(value)) }
            if let issue = journal.issue ?? issue { Text(issue).checklistFont(.micro).foregroundStyle(.orange) }
        }
    }

    private func binding(_ value: TicketAssignmentDraft) -> Binding<TicketAssignmentDraft> {
        Binding(get: { draft ?? value }, set: { draft = $0 })
    }

    private var currentAssignment: some View {
        let selection = context.target.record["planned_assignee"]
        let kind = selection["kind"].string ?? selection.string
        let label = workers?.rows.first { $0.id == selection["session_id"].string.opaqueID }?.label
        return LabeledContent("Current plan", value: label ?? (kind == "human" ? "Me" : kind == "agent" ? "Worker" : "Unassigned"))
    }

    private func form(_ value: Binding<TicketAssignmentDraft>) -> some View {
        let current = value.wrappedValue
        return VStack(alignment: .leading, spacing: Spacing.group) {
            choiceMenu(value)
            TextField(current.choice.requiresReason(current.existing) ? "Required assignment reason" : "Assignment reason (optional)",
                      text: value.reason, axis: .vertical)
            Text("Up to \(current.choice.reasonLimit.formatted()) UTF-8 bytes.").checklistFont(.micro).foregroundStyle(.secondary)
            if loading { ProgressView("Checking worker eligibility…").controlSize(.small) }
            if workers == nil, !loading { Button("Retry worker eligibility", action: retryWorkers) }
            if !isCurrent(current) { reviewDraft(current) }
            CommitButton("Save planned assignment", key: "save-assignment", entry: entry,
                         style: (true, false, canSubmit(current))) { submit(current) }
        }
        .disabled(journal.submitting || context.session.blocked)
    }

    private func retryWorkers() { Task { await readWorkers() } }

    private func choiceMenu(_ value: Binding<TicketAssignmentDraft>) -> some View {
        Menu(value.wrappedValue.choice.name) {
            Button("Unassigned") { value.wrappedValue.choice = .unassigned }
            Button("Me") { value.wrappedValue.choice = .owner }
            if let workers { workerOptions(workers, draft: value) }
        }.accessibilityLabel("Planned assignee")
    }

    @ViewBuilder private func workerOptions(_ workers: TicketWorkers, draft: Binding<TicketAssignmentDraft>) -> some View {
        Divider()
        if workers.rows.isEmpty { Text("No active workers match this ticket’s implementation policy.") }
        ForEach(workers.rows) { worker in
            Button(worker.label + " · " + worker.provider.capitalized + " · " + worker.selector) {
                draft.wrappedValue.choice = .worker(worker, policy: workers.policy)
            }
        }
    }

    private func reviewDraft(_ value: TicketAssignmentDraft) -> some View {
        section("Review current assignment") {
            Text("The ticket, policy or worker changed. Your draft is saved on this Mac.")
                .foregroundStyle(.orange).checklistFont(.micro)
            Button("Review this choice on the current revision") { rebase(value) }
                .disabled(!context.canWrite || context.target.locked || refreshedChoice(value.choice) == nil)
        }
    }

    private func refreshedChoice(_ choice: TicketAssignmentChoice) -> TicketAssignmentChoice? {
        guard case let .worker(worker, _) = choice else { return choice }
        guard let workers, let candidate = workers.rows.first(where: worker.matches) else { return nil }
        return .worker(candidate, policy: workers.policy)
    }

    private func isCurrent(_ value: TicketAssignmentDraft) -> Bool {
        value.revision == context.target.revision && value.choice.sameAuthority(as: refreshedChoice(value.choice))
    }

    private func canSubmit(_ value: TicketAssignmentDraft) -> Bool {
        context.canWrite && !context.target.locked && !context.target.archived && isCurrent(value) && value.validReason
    }

    private func rebase(_ value: TicketAssignmentDraft) {
        guard let choice = refreshedChoice(value.choice) else { return }
        do {
            var replacement = try TicketAssignmentDraft(context.target, choice: choice)
            replacement.reason = value.reason
            draft = replacement
        } catch { context.session.display(error) }
    }

    private func load() async {
        do {
            let existing = try await context.channel.readDraft(TicketAssignmentDraft.self, form: .assignment)
            guard !Task.isCancelled else { return }
            if let existing, existing.revision.id == context.target.id { draft = existing }
            else { draft = try TicketAssignmentDraft(context.target, choice: defaultChoice) }
        } catch {
            if !Task.isCancelled { issue = TicketActionIssue.message(error) }
        }
        await readWorkers()
    }

    private var defaultChoice: TicketAssignmentChoice {
        let value = context.target.record["planned_assignee"]
        return value["kind"].string == "human" || value.string == "human" ? .owner : .unassigned
    }

    private func readWorkers() async {
        loading = true
        defer { loading = false }
        do {
            let result = try await TicketWorkers.read(context.target.id, using: context.client)
            if !Task.isCancelled { workers = result }
        } catch {
            if !Task.isCancelled { issue = TicketActionIssue.message(error) }
        }
    }

    private func stage(prior: TicketAssignmentDraft?, latest: TicketAssignmentDraft?) {
        guard prior != nil, let latest else { return }
        journal.stage(latest, form: .assignment, context: context)
    }

    private func submit(_ value: TicketAssignmentDraft) {
        guard canSubmit(value) else { return }
        journal.submit(value, form: .assignment, context: context) { try value.command() }
    }
}
