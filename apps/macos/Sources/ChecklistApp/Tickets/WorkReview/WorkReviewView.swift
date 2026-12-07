import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct WorkReviewHooks {
    let openEvidence: (EvidenceTarget) -> Void
    let refresh: () -> Void
    let openRequirements: (() -> Void)?

    public init(openEvidence: @escaping (EvidenceTarget) -> Void, refresh: @escaping () -> Void,
                openRequirements: (() -> Void)? = nil) {
        self.openEvidence = openEvidence
        self.refresh = refresh
        self.openRequirements = openRequirements
    }
}

public struct WorkReviewView: View {
    let client: ChecklistClient
    let snapshot: WorkReviewSnapshot
    let canWrite: Bool
    let hooks: WorkReviewHooks

    public init(client: ChecklistClient, snapshot: WorkReviewSnapshot, canWrite: Bool, hooks: WorkReviewHooks) {
        self.client = client
        self.snapshot = snapshot
        self.canWrite = canWrite
        self.hooks = hooks
    }

    public var body: some View {
        WorkReviewContent(client: client, snapshot: snapshot, canWrite: canWrite, hooks: hooks)
            .id(WorkReviewViewIdentity(ticket: snapshot.ticket, client: ObjectIdentifier(client)))
    }
}

private struct WorkReviewViewIdentity: Hashable {
    let ticket: WatchID
    let client: ObjectIdentifier
}

private struct WorkReviewContent: View {
    let client: ChecklistClient
    let snapshot: WorkReviewSnapshot
    let canWrite: Bool
    let hooks: WorkReviewHooks
    @State private var state = WorkReviewState()
    @State private var policy: WatchValue?
    @State private var prompt: WorkReviewPrompt?
    @State private var refreshID = UUID()

    private var read: WorkReviewRead { .init(client: client, ticket: snapshot.ticket) }
    private var transactions: WorkReviewTransactions { .init(read: read) }
    private var enabled: Bool { canWrite && !state.busy && state.pending == nil && snapshot.exactTicket && !snapshot.isClosed }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            if snapshot.exactTicket {
                if snapshot.health["revision"].integer == snapshot.revision {
                    WorkHealthView(health: snapshot.health)
                }
                workActions
                operationStatus
                WorkAttemptHistory(snapshot: snapshot, state: state, read: read, canCheckClosure: enabled) {
                    choose(.recovery($0))
                }
                WorkReviewSubmissions(snapshot: snapshot, timeline: state.timeline, policy: policy?["policy"],
                                      access: submissionsAccess)
                WorkFindingHistory(supplied: snapshot.rows("finding_resolutions"), events: state.timeline.events)
            }
        }
        .task(id: loadKey) { await reload() }
        .task(id: loadKey) { await state.loadSessions(using: read) }
        .sheet(item: $prompt) { active in
            WorkReviewPromptView(prompt: active, read: read, enabled: enabled && active.revision == snapshot.revision) {
                run($0)
            }
        }
    }

    private var loadKey: LoadKey { LoadKey(revision: snapshot.revision, refresh: refreshID, writable: canWrite) }
    private var submissionsAccess: WorkReviewSubmissionAccess {
        .init(read: read, enabled: enabled, hooks: hooks, choose: choose)
    }

    private var workActions: some View {
        section("Work actions") {
            if snapshot.canStart, let revision = policy?["revision"].integer {
                Button(implementationLabel) { run(.start(policyRevision: revision)) }.disabled(!enabled)
            }
            if let credential = state.credential, snapshot.activeAttempt.opaqueID == credential.attempt.opaqueID {
                credentialActions(credential).disabled(!enabled)
            } else if let attempt = snapshot.activeWorkAttempt, let original = state.originalClaim,
                      original.matches(attempt), !state.unavailable.contains("work_claim_recover") {
                Button("Recover my claim credential") { run(.claimRecovery(attempt, original: original)) }.disabled(!enabled)
            } else if snapshot.activeAttempt != nil && snapshot.ownerAssigned {
                Text("There is an active claim. Its credential is unavailable in this window.")
                    .checklistFont(.caption).foregroundStyle(.secondary)
            }
            ticketActions
        }
    }

    private var implementationLabel: String {
        snapshot.rows("findings").contains { $0["state"].string == "open" } ? "Start fixing findings" : "Start my work"
    }

    @ViewBuilder private func credentialActions(_ credential: WorkCredential) -> some View {
        if credential.phase == "implementation" {
            HStack {
                Button("Save checkpoint…") { choose(.checkpoint(credential)) }
                Button("Submit evidence…") { choose(.artifacts(credential)) }
            }
            if snapshot.canRecordDecision(policy: credential.policy) {
                Button("Submit recorded decision…") { choose(.decision(credential)) }
            }
        }
        if credential.phase == "implementation" || snapshot.canReleasePriorReview(credential) {
            Button(credential.phase == "review" ? "Release prior owner review…" : "Release claim…") {
                choose(.release(credential))
            }
        }
    }

    @ViewBuilder private var ticketActions: some View {
        if snapshot.canAcknowledge {
            Button("Acknowledge review rules…") { choose(.acknowledge(nil)) }.disabled(!enabled)
        } else if let credential = state.credential, snapshot.pendingPolicy(for: credential) != nil {
            Button("Acknowledge updated review rules…") { choose(.acknowledge(credential)) }.disabled(!enabled)
        } else if snapshot.ownerAssigned, snapshot.activeAttempt != nil, snapshot.task["pending_policy_revision"].integer != nil {
            Text("Recover the active implementation credential to acknowledge the pending rules.")
                .checklistFont(.caption).foregroundStyle(.secondary)
        }
        completionAction
        if let attempt = snapshot.activeWorkAttempt, attempt.state == "active", !state.unavailable.contains("work_recover") {
            Button("Check stopped work…") { choose(.recovery(attempt)) }
                .disabled(!enabled)
        }
    }

    @ViewBuilder private var completionAction: some View {
        if let release = snapshot.task["release_hold"].text("release_set") {
            LabeledContent("Held for release set", value: release).checklistFont(.captionStrong)
            WorkRecordFacts(value: snapshot.task["release_hold"], keys: ["reason"])
        } else if snapshot.activeAttempt == nil, snapshot.manifest != nil {
            Button("Check gates and complete…") { choose(.complete) }.disabled(!enabled)
        }
    }

    @ViewBuilder private var operationStatus: some View {
        if let message = state.message { Text(message).checklistFont(.caption).textSelection(.enabled) }
        if let pending = state.pending {
            HStack {
                Text("Waiting for the " + pending.method.workLabel.lowercased() + " receipt.")
                    .checklistFont(.caption)
                Button("Check receipt", action: checkReceipt)
                    .disabled(!canWrite || state.busy)
            }
        }
        if state.busy { ProgressView().controlSize(.small) }
    }

    private func checkReceipt() { Task { await state.recover(using: transactions, completed: refresh) } }

    private func reload() async {
        guard snapshot.exactTicket else { return }
        await state.restore(snapshot: snapshot, transactions: transactions)
        do {
            let current = try await read.policy()
            try Task.checkCancellation()
            policy = current
        } catch { if !Task.isCancelled { policy = nil } }
        if !Task.isCancelled { await state.history(using: read, more: false) }
    }

    private func choose(_ kind: WorkReviewPrompt.Kind) {
        guard enabled else { return }
        prompt = .init(kind: kind, revision: snapshot.revision)
    }

    private func run(_ operation: WorkReviewCommand) {
        guard enabled else { return }
        Task { await state.run(operation, using: snapshot, transactions: transactions, completed: refresh) }
    }

    private func refresh() {
        refreshID = UUID()
        hooks.refresh()
    }

    private struct LoadKey: Hashable {
        let revision: Int64?
        let refresh: UUID
        let writable: Bool
    }
}
