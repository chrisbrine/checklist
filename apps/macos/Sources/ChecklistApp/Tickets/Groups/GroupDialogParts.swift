import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct GroupDialog<Fields: View>: View {
    let title: String
    let running: Bool
    @ViewBuilder let fields: () -> Fields

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            heading(title)
            fields()
        }
        .padding(Spacing.page)
        .frame(width: 530)
        .interactiveDismissDisabled(running)
    }
}

struct GroupMutationFooter: View {
    @Environment(\.dismiss) private var dismiss
    let state: GroupMutationState
    let action: String
    let valid: Bool
    let clearDraft: Bool
    let submit: () async -> WatchID?
    let onCommitted: (WatchID) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if let issue = state.issue {
                Text(issue).foregroundStyle(Color.checklistSecondaryText).fixedSize(horizontal: false, vertical: true)
            }
            if state.pendingID != nil {
                Text("The previous request may still be running.")
                    .checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
            }
            HStack {
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                controls
            }
            .disabled(state.running)
        }
    }

    @ViewBuilder private var controls: some View {
        if !state.isReady, state.issue != nil {
            Button("Retry") { Task { await state.restore() } }
        } else if state.pendingID != nil {
            Button("Check result") { recover(retry: false) }
            Button("Retry same request") { recover(retry: true) }
        } else {
            Button(action) { perform(submit) }
                .buttonStyle(.borderedProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(!state.canSubmit || !valid)
        }
    }

    private func recover(retry: Bool) {
        perform { await state.recover(retry: retry, clearDraft: clearDraft) }
    }

    private func perform(_ operation: @escaping () async -> WatchID?) {
        Task {
            guard let id = await operation() else { return }
            onCommitted(id)
            dismiss()
        }
    }
}
