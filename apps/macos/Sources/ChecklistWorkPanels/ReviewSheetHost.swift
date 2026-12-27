import ChecklistStyle
import ChecklistTicketIntents
import ChecklistTransport
import ChecklistWorkReview
import SwiftUI

/// Guarded native sheet host for all 5 `ReviewEditForm` intents (rows 147-153).
/// Preserves row 147 (read-only project review requirements) and row 153 (read-only verdict history, no verdict recording).
/// Supports Codex, Claude, and Gemini in independent review preparation.
package struct ReviewSheetHost: View {
    private let client: ChecklistClient
    private let intent: ReviewFormIntent
    private let entry: FormEntry
    private let callbacks: ReviewSheetCallbacks

    package init(
        client: ChecklistClient,
        intent: ReviewFormIntent,
        entry: FormEntry,
        callbacks: ReviewSheetCallbacks
    ) {
        self.client = client
        self.intent = intent
        self.entry = entry
        self.callbacks = callbacks
    }

    package var body: some View {
        let spec = WorkSheetSpec(
            target: (intent.project, intent.task, nil),
            presentation: (sheetTitle, "review", 480, entry),
            onChanged: callbacks.onChanged,
            close: callbacks.close
        )
        WorkSheetShell(client: client, spec: spec) { loaded, read, state, send in
            formBody(loaded, read: read, state: state, send: send)
        }
    }

    private var sheetTitle: String {
        switch intent.form {
        case .prepare: "Prepare independent review"
        case .retry: "Retry review gate"
        case .inspect: "Review submission and verdicts"
        case .waive: "Waive finding"
        case .release: "Release prior owner review"
        }
    }

    @ViewBuilder
    private func formBody(
        _ loaded: WorkLoadedTicket,
        read: WorkReviewRead,
        state: WorkReviewState,
        send: @escaping (WorkReviewCommand) -> Void
    ) -> some View {
        let canAct = !state.busy && state.pending == nil && loaded.snapshot.exactTicket && !loaded.snapshot.isClosed
        switch intent.form {
        case .prepare:
            prepareBody(loaded, read: read)
        case .retry:
            retryBody(loaded, read: read, enabled: canAct, send: send)
        case .inspect:
            inspectBody(loaded)
        case .waive:
            waiveBody(loaded, read: read, enabled: canAct, send: send)
        case .release:
            releaseBody(loaded, read: read, state: state, enabled: canAct, send: send)
        }
    }

    @ViewBuilder private func prepareBody(_ loaded: WorkLoadedTicket, read: WorkReviewRead) -> some View {
        if let request = matchingRequest(loaded.snapshot, predicate: \.canPrepareInstruction) {
            WorkPrepareReview(read: read, request: request, onClose: callbacks.close)
        } else {
            Text("No queued independent review gate is available to prepare for this submission.")
                .checklistFont(.callout).foregroundStyle(.secondary)
        }
    }

    @ViewBuilder
    private func retryBody(
        _ loaded: WorkLoadedTicket,
        read: WorkReviewRead,
        enabled: Bool,
        send: @escaping (WorkReviewCommand) -> Void
    ) -> some View {
        if let manifest = loaded.snapshot.manifest,
           let request = matchingRequest(loaded.snapshot, predicate: \.canRetry) {
            WorkReviewPromptView(
                prompt: WorkReviewPrompt(kind: .review(manifest: manifest, gate: request.gate, prior: request),
                                         revision: loaded.snapshot.revision),
                read: read,
                enabled: enabled && loaded.snapshot.activeAttempt == nil,
                onCancel: callbacks.close,
                submit: send
            )
        } else {
            Text("No blocked or evidence-requested review gate can be retried right now.")
                .checklistFont(.callout).foregroundStyle(.secondary)
        }
    }

    private func inspectBody(_ loaded: WorkLoadedTicket) -> some View {
        ScrollView {
            inspectStack(loaded)
        }
        .frame(maxHeight: 420)
    }

    private func inspectStack(_ loaded: WorkLoadedTicket) -> some View {
        let openReq = callbacks.onOpenRequirements.map { fn in { fn(loaded.ticket) } }
        let manifest = currentManifest(in: loaded.snapshot)
        let verdicts = loaded.snapshot.rows("reviews").compactMap(WorkReviewRecord.init)
        return VStack(alignment: .leading, spacing: Spacing.group) {
            WorkReviewRequirementsSummary(policy: loaded.policy?["policy"], kind: loaded.snapshot.task["kind"].string, edit: openReq)
            Text("Independent verdicts are recorded by an eligible reviewer; this view is read-only.")
                .checklistFont(.caption).foregroundStyle(.secondary)
            if let manifest {
                WorkSubmissionEvidence(manifest: manifest, ticket: loaded.ticket, historical: false, open: { _ in })
            }
            if !verdicts.isEmpty {
                WorkVerdictRows(records: verdicts, events: [], ticket: loaded.ticket, open: { _ in })
            }
        }
    }

    private func currentManifest(in snapshot: WorkReviewSnapshot) -> WatchValue? {
        guard let manifestID = snapshot.manifest else { return nil }
        return snapshot.rows("manifests").first { $0["id"].string.opaqueID == manifestID.opaqueID }
    }

    @ViewBuilder
    private func waiveBody(
        _ loaded: WorkLoadedTicket,
        read: WorkReviewRead,
        enabled: Bool,
        send: @escaping (WorkReviewCommand) -> Void
    ) -> some View {
        if let finding = matchingFinding(loaded.snapshot), loaded.snapshot.canWaive(finding) {
            WorkReviewPromptView(
                prompt: WorkReviewPrompt(kind: .waiver(finding), revision: loaded.snapshot.revision),
                read: read,
                enabled: enabled,
                onCancel: callbacks.close,
                submit: send
            )
        } else {
            Text("The selected finding is no longer open or cannot be waived on this ticket.")
                .checklistFont(.callout).foregroundStyle(.secondary)
        }
    }

    @ViewBuilder
    private func releaseBody(
        _ loaded: WorkLoadedTicket,
        read: WorkReviewRead,
        state: WorkReviewState,
        enabled: Bool,
        send: @escaping (WorkReviewCommand) -> Void
    ) -> some View {
        if let credential = state.credential, loaded.snapshot.canReleasePriorReview(credential) {
            WorkReviewPromptView(
                prompt: WorkReviewPrompt(kind: .release(credential), revision: loaded.snapshot.revision),
                read: read,
                enabled: enabled,
                onCancel: callbacks.close,
                submit: send
            )
        } else {
            Text("No active prior owner review claim credential is held in this Mac's claim vault.")
                .checklistFont(.callout).foregroundStyle(.secondary)
        }
    }

    private func matchingRequest(
        _ snapshot: WorkReviewSnapshot,
        predicate: (WorkReviewRequest) -> Bool
    ) -> WorkReviewRequest? {
        guard let manifest = snapshot.manifest else { return nil }
        let requests = snapshot.rows("review_requests").compactMap {
            WorkReviewRequest($0, ticket: snapshot.ticket, manifest: manifest)
        }
        if let targetID = intent.targetID?.rawValue.opaqueID {
            return requests.first { $0.id == targetID && predicate($0) }
        }
        return requests.first(where: predicate)
    }

    private func matchingFinding(_ snapshot: WorkReviewSnapshot) -> WatchValue? {
        let findings = snapshot.rows("findings")
        guard let targetID = intent.targetID?.rawValue.opaqueID else { return nil }
        return findings.first { $0["id"].string.opaqueID == targetID }
    }
}
