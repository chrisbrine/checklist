import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct WorkReviewPrompt: Identifiable {
    let id = UUID()
    let kind: Kind
    let revision: Int64?

    enum Kind {
        case checkpoint(WorkCredential)
        case release(WorkCredential)
        case artifacts(WorkCredential)
        case decision(WorkCredential)
        case acknowledge(WorkCredential?)
        case complete
        case review(manifest: String, gate: String, prior: WorkReviewRequest?)
        case waiver(WatchValue)
        case recovery(WorkAttemptTarget)
    }
}

struct WorkReviewPromptView: View {
    let prompt: WorkReviewPrompt
    let read: WorkReviewRead
    let enabled: Bool
    let submit: (WorkReviewCommand) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            if !enabled {
                Text("The selected ticket changed or is unavailable. Reopen this form before applying.")
                    .checklistFont(.caption).foregroundStyle(.secondary)
            }
            form
        }
        .padding(Spacing.page)
        .frame(width: 510)
    }

    @ViewBuilder private var form: some View {
        switch prompt.kind {
        case .checkpoint(let credential):
            text("Save checkpoint", field: "Progress and next step") { .checkpoint(credential, progress: $0) }
        case .release(let credential):
            text("Release this claim", field: "Reason for releasing",
                 guidance: "The claim ends and the work returns for pickup.") { .release(credential, reason: $0) }
        case .artifacts(let credential):
            ArtifactSubmissionForm(read: read, enabled: enabled) { send(.evidence(credential, .files($0))) }
        case .decision(let credential):
            WorkDecisionForm(credential: credential, transactions: .init(read: read), enabled: enabled) {
                send(.evidence(credential, .decision($0)))
            }
        case .acknowledge(let credential):
            let guidance = credential.map { _ in
                "Save a checkpoint under the pending rules before acknowledging them."
            }
            text("Acknowledge current review rules", field: "Reason for acknowledging", guidance: guidance) {
                .acknowledge($0, credential: credential)
            }
        case .complete:
            CompletionPrompt(enabled: enabled) { send(.complete(accepted: nil)) }
        case .review(let manifest, let gate, let prior):
            WorkReviewRequestForm(read: read, manifest: manifest, gate: gate, prior: prior, enabled: enabled) {
                send(.review($0))
            }
        case .waiver(let finding):
            text("Record owner waiver", field: "Reason for waiving",
                 guidance: "This records your reason for waiving the selected finding. Other review requirements still apply.") {
                .waive(.init(finding: finding, reason: $0))
            }
        case .recovery(let attempt):
            WorkRecoveryForm(attempt: attempt, enabled: enabled) { send(.recover(attempt)) }
        }
    }

    private func text(_ title: String, field: String, guidance: String? = nil,
                      command: @escaping (String) -> WorkReviewCommand) -> some View {
        WorkTextPrompt(title: title, field: field, guidance: guidance, enabled: enabled) { send(command($0)) }
    }

    private func send(_ command: WorkReviewCommand) {
        guard enabled else { return }
        submit(command)
        dismiss()
    }
}

private struct WorkTextPrompt: View {
    let title: String
    let field: String
    let guidance: String?
    let enabled: Bool
    let apply: (String) -> Void
    @State private var value = ""

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text(title).checklistFont(.title)
            if let guidance { Text(guidance).checklistFont(.callout) }
            TextField(field, text: $value, axis: .vertical).lineLimit(3...7).textFieldStyle(.roundedBorder)
            WorkFormActions(title: title, enabled: enabled && !value.workText.isEmpty) { apply(value) }
        }
    }
}

private struct CompletionPrompt: View {
    let enabled: Bool
    let apply: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text("Complete ticket").checklistFont(.title)
            Text("The service checks the current submission, required verdicts, findings, prerequisites, and holds before completing the ticket.")
                .checklistFont(.callout)
            WorkFormActions(title: "Check gates and complete", enabled: enabled, apply: apply)
        }
    }
}

struct WorkFormActions: View {
    let title: String
    let enabled: Bool
    let apply: () -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        HStack {
            Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
            Spacer()
            Button(title, action: apply).buttonStyle(.borderedProminent).disabled(!enabled)
        }
    }
}
