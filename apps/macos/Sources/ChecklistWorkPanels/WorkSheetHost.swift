import ChecklistStyle
import ChecklistTicketIntents
import ChecklistTransport
import ChecklistTrustedControls
import ChecklistWorkReview
import SwiftUI

/// Guarded native sheet host for all 9 `WorkEditForm` intents (rows 139-143, 154).
/// Opening reads native ticket state and local claim drafts only; zero commands sign without a settled `CommitButton` press.
package struct WorkSheetHost: View {
    private let client: ChecklistClient
    private let intent: WorkFormIntent
    private let entry: FormEntry
    private let onChanged: () -> Void
    private let close: () -> Void

    package init(
        client: ChecklistClient,
        intent: WorkFormIntent,
        entry: FormEntry,
        onChanged: @escaping () -> Void = {},
        close: @escaping () -> Void
    ) {
        self.client = client
        self.intent = intent
        self.entry = entry
        self.onChanged = onChanged
        self.close = close
    }

    package var body: some View {
        let spec = WorkSheetSpec(
            target: (intent.target.project, intent.target.id, intent.target.revision),
            presentation: (sheetTitle, "work", 460, entry),
            onChanged: onChanged,
            close: close
        )
        WorkSheetShell(client: client, spec: spec) { loaded, read, state, send in
            formContent(loaded, read: read, state: state, send: send)
        }
    }

    private var sheetTitle: String {
        switch intent.form {
        case .start: "Start my work"
        case .checkpoint: "Save checkpoint"
        case .submit: "Submit evidence"
        case .decision: "Submit recorded decision"
        case .release: "Release claim"
        case .acknowledge: "Acknowledge review rules"
        case .recoverClaim: "Recover claim credential"
        case .checkStopped: "Check stopped work"
        case .complete: "Check gates and complete"
        }
    }

    @ViewBuilder
    private func formContent(
        _ loaded: WorkLoadedTicket,
        read: WorkReviewRead,
        state: WorkReviewState,
        send: @escaping (WorkReviewCommand) -> Void
    ) -> some View {
        if !loaded.revisionMatches {
            Text("This ticket changed. Close this sheet and reopen from the latest details.")
                .checklistFont(.callout).foregroundStyle(.secondary)
        } else {
            let canAct = !state.busy && state.pending == nil && loaded.snapshot.exactTicket && !loaded.snapshot.isClosed
            switch intent.form {
            case .start:
                startForm(loaded, enabled: canAct, send: send)
            case .recoverClaim:
                recoverClaimForm(loaded, state: state, enabled: canAct, send: send)
            default:
                promptBody(loaded, read: read, state: state, enabled: canAct, send: send)
            }
        }
    }

    @ViewBuilder
    private func startForm(_ loaded: WorkLoadedTicket, enabled: Bool, send: @escaping (WorkReviewCommand) -> Void) -> some View {
        if loaded.snapshot.canStart, let policyRev = loaded.policy?["revision"].integer {
            Text("Start your own implementation claim on this ticket under current policy revision \(policyRev).")
                .checklistFont(.callout)
            HStack {
                Spacer()
                CommitButton("Start my work", key: "work-start", style: (true, false, enabled)) {
                    send(.start(policyRevision: policyRev))
                }
            }
        } else {
            Text("This ticket cannot be started right now. Check readiness, prerequisites, or active claims.")
                .checklistFont(.callout).foregroundStyle(.secondary)
        }
    }

    @ViewBuilder
    private func recoverClaimForm(
        _ loaded: WorkLoadedTicket,
        state: WorkReviewState,
        enabled: Bool,
        send: @escaping (WorkReviewCommand) -> Void
    ) -> some View {
        if let attempt = loaded.snapshot.activeWorkAttempt,
           let original = state.originalClaim,
           original.matches(attempt),
           !state.unavailable.contains("work_claim_recover") {
            Text("Recover a fresh claim credential for your active implementation attempt using the retained original receipt.")
                .checklistFont(.callout)
            HStack {
                Spacer()
                CommitButton("Recover claim credential", key: "work-recover-claim", style: (true, false, enabled)) {
                    send(.claimRecovery(attempt, original: original))
                }
            }
        } else {
            Text("No recoverable owner claim receipt is stored for the active attempt on this Mac.")
                .checklistFont(.callout).foregroundStyle(.secondary)
        }
    }

    @ViewBuilder
    private func promptBody(
        _ loaded: WorkLoadedTicket,
        read: WorkReviewRead,
        state: WorkReviewState,
        enabled: Bool,
        send: @escaping (WorkReviewCommand) -> Void
    ) -> some View {
        if let kind = resolvePromptKind(loaded.snapshot, state: state) {
            WorkReviewPromptView(
                prompt: WorkReviewPrompt(kind: kind, revision: loaded.snapshot.revision),
                read: read,
                enabled: enabled,
                onCancel: close,
                submit: send
            )
        } else {
            Text(unavailableReason(for: intent.form))
                .checklistFont(.callout).foregroundStyle(.secondary)
        }
    }

    private func resolvePromptKind(_ snapshot: WorkReviewSnapshot, state: WorkReviewState) -> WorkReviewPrompt.Kind? {
        ownerClaimPromptKind(snapshot, state: state) ?? ticketLifecyclePromptKind(snapshot, state: state)
    }

    private func ownerClaimPromptKind(_ snapshot: WorkReviewSnapshot, state: WorkReviewState) -> WorkReviewPrompt.Kind? {
        switch intent.form {
        case .checkpoint:
            return activeOwnerCredential(snapshot, state: state, phase: "implementation").map(WorkReviewPrompt.Kind.checkpoint)
        case .submit:
            return activeOwnerCredential(snapshot, state: state, phase: "implementation").map(WorkReviewPrompt.Kind.artifacts)
        case .decision:
            guard let cred = activeOwnerCredential(snapshot, state: state, phase: "implementation"),
                  snapshot.canRecordDecision(policy: cred.policy) else { return nil }
            return .decision(cred)
        case .release:
            return releasableCredential(snapshot, state: state).map(WorkReviewPrompt.Kind.release)
        default:
            return nil
        }
    }

    private func ticketLifecyclePromptKind(_ snapshot: WorkReviewSnapshot, state: WorkReviewState) -> WorkReviewPrompt.Kind? {
        switch intent.form {
        case .acknowledge:
            if snapshot.canAcknowledge { return .acknowledge(nil) }
            guard let cred = state.credential, snapshot.pendingPolicy(for: cred) != nil else { return nil }
            return .acknowledge(cred)
        case .checkStopped:
            guard let attempt = snapshot.activeWorkAttempt, attempt.state == "active" else { return nil }
            return .recovery(attempt)
        case .complete:
            guard snapshot.activeAttempt == nil, snapshot.manifest != nil,
                  snapshot.task["release_hold"].text("release_set") == nil else { return nil }
            return .complete
        default:
            return nil
        }
    }

    private func activeOwnerCredential(
        _ snapshot: WorkReviewSnapshot, state: WorkReviewState, phase: String
    ) -> WorkCredential? {
        guard let cred = state.credential, cred.phase == phase,
              snapshot.activeAttempt.opaqueID == cred.attempt.opaqueID else { return nil }
        return cred
    }

    private func releasableCredential(_ snapshot: WorkReviewSnapshot, state: WorkReviewState) -> WorkCredential? {
        guard let cred = state.credential,
              snapshot.activeAttempt.opaqueID == cred.attempt.opaqueID,
              cred.phase == "implementation" || snapshot.canReleasePriorReview(cred) else { return nil }
        return cred
    }

    private func unavailableReason(for form: WorkEditForm) -> String {
        switch form {
        case .checkpoint, .submit, .decision, .release:
            return "An active owner claim credential in this Mac's claim vault is required."
        case .acknowledge:
            return "No pending review rules require acknowledgment on this ticket."
        case .checkStopped:
            return "No active attempt is eligible for stopped-work closure verification."
        case .complete:
            return "Completion requires a current submission with no active attempt or release hold."
        case .start, .recoverClaim:
            return "This action is not available for the current ticket state."
        }
    }
}
