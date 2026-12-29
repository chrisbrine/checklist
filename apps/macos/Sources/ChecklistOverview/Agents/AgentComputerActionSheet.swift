import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct AgentComputerActionSheet: View {
    let target: AgentComputerAction
    let committed: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var confirmed: AgentComputerAction.Confirmed?
    @State private var pending: String?
    @State private var issue: String?
    @State private var submitting = false
    @State private var unavailable = false

    package init(target: AgentComputerAction, committed: @escaping () -> Void) {
        self.target = target
        self.committed = committed
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text(title).checklistFont(.title).accessibilityAddTraits(.isHeader)
            Text(explanation).fixedSize(horizontal: false, vertical: true)
            if let issue { Text(issue).foregroundStyle(.secondary) }
            if unavailable { Text("Computer action unavailable").foregroundStyle(.secondary) }
            if let pending { LabeledContent("Pending command", value: pending).textSelection(.enabled) }
            controls
        }
        .padding(Spacing.section).frame(width: 420, alignment: .leading)
        .interactiveDismissDisabled(submitting)
        .task { await load() }
    }

    private var title: String {
        switch target.kind {
        case .grantFull: "Give \(target.computer.label) full access?"
        case .revoke: "Revoke \(target.computer.label)?"
        }
    }

    private var explanation: String {
        let agent = target.selection.session.label
        switch target.kind {
        case .grantFull:
            return "The enrollment used by \(agent) will get full capabilities in its existing approved projects and workspaces. Prior workspace proofs will need to be renewed."
        case .revoke:
            return "This stops Checklist access for the enrollment used by \(agent). That enrollment will need to be approved again before it can connect."
        }
    }

    private var actionTitle: String {
        switch target.kind {
        case .grantFull: "Give full access"
        case .revoke: "Revoke computer"
        }
    }

    private var controls: some View {
        HStack {
            Spacer()
            Button("Close", role: .cancel) { dismiss() }.keyboardShortcut(.cancelAction)
            if !unavailable { submitButton }
        }
        .disabled(submitting)
    }

    private var submitButton: some View {
        Button(pending == nil ? actionTitle : "Check status", role: pending == nil && target.kind == .revoke ? .destructive : nil) {
            Task { await run() }
        }
        .disabled(confirmed == nil || submitting)
    }

    private func load() async {
        do {
            let snapshot = try await target.confirm()
            pending = try await target.pending(snapshot)
            confirmed = snapshot
        } catch { handle(error) }
    }

    private func run() async {
        guard let confirmed, !submitting else { return }
        submitting = true
        issue = nil
        defer { submitting = false }
        do {
            let result: OwnerResult
            if let pending { result = try await target.recover(pending, confirmed: confirmed) }
            else { result = try await target.send(confirmed) }
            switch result {
            case .pending(let id): pending = id
            case .committed:
                dismiss()
                committed()
            }
        } catch { handle(error) }
    }

    private func handle(_ error: any Error) {
        if let error = error as? ClientError, error.isUnavailableProjection {
            unavailable = true
            return
        }
        issue = computerActionIssue(error)
    }
}

func computerActionIssue(_ error: any Error) -> String {
    switch error {
    case ClientError.invalidRequest, ClientError.refused(_, "INVALID_INPUT"): "Check the enrollment and try again."
    case ClientError.refused(_, "FORBIDDEN"): "This enrollment is no longer eligible for the change."
    case ClientError.refused(_, "NOT_FOUND"): "The computer or its active enrollment could not be found."
    case ClientError.refused(_, "OWNER_PROOF_REFUSED"): "The server refused the owner signature. Refresh before trying again."
    case ClientError.refused(_, "CONFLICT"), ClientError.refused(_, "IDEMPOTENCY_CONFLICT"):
        "The request conflicts with the current computer or enrollment. Refresh before trying again."
    default: ownerIssue(error)
    }
}
