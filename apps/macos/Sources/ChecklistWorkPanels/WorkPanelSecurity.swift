import ChecklistStyle
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import ChecklistWatchCore
import ChecklistWorkReview
import Foundation
import SwiftUI

/// Defense-in-depth guard ensuring claim tokens and sensitive transport fields never leak into UI text, replies, or logs.
package enum WorkSecretGuard {
    package static let forbiddenFields: Set<String> = [
        "claim_token", "attempt_token", "session_token", "direction_cursor", "destination_token",
        "authorization_secret", "authorization_token", "owner_signature", "signature",
        "lease_id", "hold_id", "membership_snapshot", "object_key", "proof_id",
        "host_path", "workspace_path", "working_directory", "local_path",
    ]

    /// Recursively removes every forbidden secret or host-path key from a decoded payload.
    package static func scrub(_ value: WatchValue) -> WatchValue {
        switch value {
        case .object(let fields):
            var clean: [String: WatchValue] = [:]
            for (key, item) in fields where !forbiddenFields.contains(key.lowercased()) {
                clean[key] = scrub(item)
            }
            return .object(clean)
        case .array(let items):
            return .array(items.map(scrub))
        default:
            return value
        }
    }

    /// True if any forbidden secret key appears anywhere in `value`.
    package static func containsSecretField(in value: WatchValue) -> Bool {
        switch value {
        case .object(let fields):
            return fields.contains { key, item in
                forbiddenFields.contains(key.lowercased()) || containsSecretField(in: item)
            }
        case .array(let items):
            return items.contains(where: containsSecretField(in:))
        default:
            return false
        }
    }

    /// Redacts 64-hex claim tokens and any explicit canary/secret values from diagnostic strings and UI messages.
    package static func redactLog(_ text: String, secrets: [String] = []) -> String {
        var result = text
        for secret in secrets where !secret.isEmpty {
            result = result.replacingOccurrences(of: secret, with: "[redacted]")
        }
        return result.replacingOccurrences(of: #"\b[0-9a-fA-F]{64}\b"#, with: "[redacted-token]", options: .regularExpression)
    }

    /// True when `canary` appears anywhere in a text or serialized value.
    package static func containsCanary(_ canary: String, in text: String) -> Bool {
        !canary.isEmpty && text.contains(canary)
    }
}

/// Independent closure proof classifier for stopped-conversation recovery (row 140).
/// Silence or missing host proof never classifies an attempt or conversation as closed.
package enum WorkClosureStatus: Equatable, Sendable {
    case confirmedClosed(receipt: String)
    case releasePending(blocker: String)
    case unproven(reason: String)

    package static func classify(
        state: String?,
        errorCode: String?,
        missingCapability: String?,
        observationRef: String?,
        blockedOn: String?
    ) -> Self {
        if state == "released", let receipt = observationRef, !receipt.isEmpty {
            return .confirmedClosed(receipt: receipt)
        }
        if errorCode == "NATIVE_CLOSURE_PENDING" || state == "release_pending",
           let receipt = observationRef, !receipt.isEmpty {
            let blocker = blockedOn?.replacingOccurrences(of: "_", with: " ") ?? "recorded work"
            return .releasePending(blocker: blocker)
        }
        if missingCapability == "native_conversation_binding" {
            return .unproven(reason: "Closure is unknown. This attempt has no verified native conversation binding.")
        }
        return .unproven(
            reason: "Closure is unknown. The host has not proved that both the native process and host registry entry are gone."
        )
    }
}

/// Read-only native snapshot assembled when opening a work, review, or handoff sheet.
/// Never signs a command, admits a write, writes to the pasteboard, or opens another app.
package struct WorkLoadedTicket: Sendable {
    package let ticket: WatchID
    package let snapshot: WorkReviewSnapshot
    package let policy: WatchValue?
    package let key: String
    package let title: String
    package let revisionMatches: Bool

    package var readOnlySummary: String {
        WorkSecretGuard.redactLog("\(key) · \(title)")
    }
}

package enum WorkTicketLoader {
    package static func load(
        client: ChecklistClient,
        project: TicketID,
        task: TicketID,
        expectedRevision: TicketID? = nil
    ) async throws -> WorkLoadedTicket {
        let ticket = WatchID(project.rawValue, task.rawValue)
        let read = WorkReviewRead(client: client, ticket: ticket)
        let taskValue = try await read.task()
        guard let revision = taskValue["revision"].integer, revision > 0 else {
            throw ClientError.stale
        }
        let context = try await OwnerTicketContextQuery(ticket: ticket, revision: revision)
            .read(using: client, fresh: true)?.value ?? .null
        let policy = try? await read.policy()
        let health = (try? await client.ownerRead(read.ticketPath + ["health"], project: ticket.project)) ?? .null
        let snapshot = WorkReviewSnapshot(ticket: ticket, task: taskValue, context: context, health: health)
        let matches = expectedRevision.map { String(revision) == $0.rawValue } ?? true
        return WorkLoadedTicket(
            ticket: ticket,
            snapshot: snapshot,
            policy: policy,
            key: taskValue["key"].string ?? ticket.id,
            title: taskValue["title"].string ?? "Ticket",
            revisionMatches: matches
        )
    }
}

/// Configuration for the shared guarded Work/Review sheet frame.
@MainActor
package struct WorkSheetSpec {
    package let project: TicketID
    package let task: TicketID
    package let expectedRevision: TicketID?
    package let title: String
    package let keyPrefix: String
    package let minWidth: CGFloat
    package let entry: FormEntry
    package let onChanged: () -> Void
    package let close: () -> Void

    package init(
        target: (project: TicketID, task: TicketID, revision: TicketID?),
        presentation: (title: String, keyPrefix: String, minWidth: CGFloat, entry: FormEntry),
        onChanged: @escaping () -> Void,
        close: @escaping () -> Void
    ) {
        self.project = target.project
        self.task = target.task
        self.expectedRevision = target.revision
        self.title = presentation.title
        self.keyPrefix = presentation.keyPrefix
        self.minWidth = presentation.minWidth
        self.entry = presentation.entry
        self.onChanged = onChanged
        self.close = close
    }
}

/// Shared guarded sheet container managing read-only ticket reload, claim-vault restore,
/// command dispatch, and guarded `Check receipt` recovery for Work and Review sheets.
package struct WorkSheetShell<BodyContent: View>: View {
    private let client: ChecklistClient
    private let spec: WorkSheetSpec
    private let content: (WorkLoadedTicket, WorkReviewRead, WorkReviewState, @escaping (WorkReviewCommand) -> Void) -> BodyContent

    @State private var loaded: WorkLoadedTicket?
    @State private var state = WorkReviewState()
    @State private var loadError: String?
    @State private var loading = true

    package init(
        client: ChecklistClient,
        spec: WorkSheetSpec,
        @ViewBuilder content: @escaping (
            WorkLoadedTicket, WorkReviewRead, WorkReviewState, @escaping (WorkReviewCommand) -> Void
        ) -> BodyContent
    ) {
        self.client = client
        self.spec = spec
        self.content = content
    }

    private var read: WorkReviewRead { WorkReviewRead(client: client, ticket: WatchID(spec.project.rawValue, spec.task.rawValue)) }
    private var transactions: WorkReviewTransactions { WorkReviewTransactions(read: read) }

    package var body: some View {
        TicketPanelFrame(
            key: loaded?.key ?? spec.task.rawValue,
            title: spec.title,
            entry: spec.entry,
            close: spec.close
        ) {
            frameBody
        }
        .task { await reload() }
    }

    private var frameBody: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            bodyState
            statusBar
        }
        .frame(minWidth: spec.minWidth, idealWidth: spec.minWidth + 60, alignment: .leading)
    }

    @ViewBuilder private var bodyState: some View {
        if loading {
            ProgressView("Reading current ticket state…").controlSize(.small)
        } else if let loadError {
            Text(WorkSecretGuard.redactLog(loadError)).checklistFont(.callout).foregroundStyle(.secondary)
        } else if let loaded {
            content(loaded, read, state) { run($0, on: loaded.snapshot) }
        }
    }

    private var statusBar: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if let message = state.message {
                Text(WorkSecretGuard.redactLog(message)).checklistFont(.caption).textSelection(.enabled)
            }
            if let pending = state.pending {
                pendingRow(pending)
            }
            if state.busy { ProgressView().controlSize(.small) }
        }
    }

    private func pendingRow(_ pending: WorkReviewTransactions.Pending) -> some View {
        HStack {
            Text("Waiting for the \(pending.method.replacingOccurrences(of: "_", with: " ")) receipt.")
                .checklistFont(.caption)
            Spacer()
            CommitButton("Check receipt", key: "\(spec.keyPrefix)-check-receipt", style: (false, false, !state.busy)) {
                Task { await state.recover(using: transactions, completed: finishAction) }
            }
        }
    }

    private func reload() async {
        loading = true
        loadError = nil
        defer { loading = false }
        do {
            let result = try await WorkTicketLoader.load(
                client: client, project: spec.project, task: spec.task, expectedRevision: spec.expectedRevision
            )
            try Task.checkCancellation()
            loaded = result
            await state.restore(snapshot: result.snapshot, transactions: transactions)
        } catch {
            if !Task.isCancelled { loadError = workIssue(error) }
        }
    }

    private func run(_ command: WorkReviewCommand, on snapshot: WorkReviewSnapshot) {
        Task { await state.run(command, using: snapshot, transactions: transactions, completed: finishAction) }
    }

    private func finishAction() {
        spec.onChanged()
        spec.close()
    }
}
