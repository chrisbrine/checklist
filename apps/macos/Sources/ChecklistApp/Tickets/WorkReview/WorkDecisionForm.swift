import ChecklistStyle
import ChecklistTrustedControls
import SwiftUI

package struct WorkDecisionForm: View {
    let credential: WorkCredential
    let transactions: WorkReviewTransactions
    let enabled: Bool
    let submit: (String) -> Void
    @State private var decision = ""
    @State private var saved: String?
    @State private var unavailable: String?
    @State private var finishing = false
    @FocusState private var focused: Bool
    @Environment(\.dismiss) private var dismiss
    @Environment(\.workFormCancel) private var envCancel

    package init(credential: WorkCredential, transactions: WorkReviewTransactions,
                 enabled: Bool, submit: @escaping (String) -> Void) {
        (self.credential, self.transactions, self.enabled, self.submit) = (credential, transactions, enabled, submit)
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text("Submit recorded decision").checklistFont(.title)
            Text("This decision becomes the submitted evidence.").checklistFont(.callout)
            TextEditor(text: $decision).frame(height: 125).padding(Spacing.tight)
                .overlay(RoundedRectangle(cornerRadius: Radius.medium).stroke(.quaternary))
                .accessibilityLabel("Decision")
                .focused($focused)
                .disabled(saved == nil || finishing)
            if let unavailable { Text(unavailable).foregroundStyle(.secondary).checklistFont(.caption) }
            actions
        }
        .task { await load() }
        .task(id: decision) { await autosave(decision) }
    }

    private var actions: some View {
        HStack {
            Button("Close", action: close).keyboardShortcut(.cancelAction).disabled(finishing)
            Spacer()
            CommitButton("Submit decision", key: "submit-decision",
                         style: (true, false, enabled && saved != nil && !decision.workText.isEmpty && !finishing),
                         action: submitDecision)
        }
    }

    private func load() async {
        do {
            let draft = try await transactions.decisionDraft(for: credential)
            try Task.checkCancellation()
            saved = draft
            decision = draft
            focused = true
        } catch { if !Task.isCancelled { unavailable = workIssue(error) } }
    }

    private func autosave(_ text: String) async {
        guard let saved, text != saved else { return }
        do {
            try await Task.sleep(for: .milliseconds(250))
            if text == decision { try await save(text) }
        } catch is CancellationError {
            return
        } catch { unavailable = workIssue(error) }
    }

    private func close() { Task { await saveAndClose() } }
    private func submitDecision() { Task { await saveAndSubmit() } }

    private func saveAndSubmit() async {
        guard !finishing else { return }
        finishing = true
        defer { finishing = false }
        let text = decision
        do {
            if text != saved { try await save(text) }
            submit(text)
        } catch { unavailable = workIssue(error) }
    }

    private func saveAndClose() async {
        guard !finishing else { return }
        finishing = true
        defer { finishing = false }
        do {
            if let saved, decision != saved { try await save(decision) }
            if let envCancel { envCancel.call() } else { dismiss() }
        } catch { unavailable = workIssue(error) }
    }

    private func save(_ text: String) async throws {
        try await transactions.saveDecision(text, for: credential)
        try Task.checkCancellation()
        saved = text
        unavailable = nil
    }
}
