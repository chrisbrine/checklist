import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

package struct ConversationAccessControls: View {
    let access: ConversationAccess
    let client: ChecklistClient
    let selected: @MainActor @Sendable () -> Bool
    let committed: @MainActor (String) async -> Void

    @Environment(\.commitEntry) private var commitEntry
    @State private var showConfirmation = false
    @State private var busy = false
    @State private var checkingOriginal = true
    @State private var pending: (id: String, original: Data?)?
    @State private var issue: String?
    @State private var unavailable = false

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.compact) {
            controls
            if commitEntry == .page, showConfirmation { inlineConfirmation }
            if let issue { Text(issue).checklistFont(.caption).foregroundStyle(.secondary) }
        }
        .task(id: access.commandFeature.content) { await restore() }
        .confirmationDialog(
            access.operation.label + " this conversation?",
            isPresented: Binding(get: { commitEntry == .native && showConfirmation }, set: { showConfirmation = $0 })
        ) {
            confirm
        } message: {
            Text(access.operation.confirmation)
        }
    }

    private var inlineConfirmation: some View {
        VStack(alignment: .leading, spacing: Spacing.compact) {
            Text(access.operation.confirmation).checklistFont(.caption)
            inlineConfirmButtons
        }
    }

    private var inlineConfirmButtons: some View {
        HStack {
            Button("Cancel") { showConfirmation = false }
            CommitButton(
                access.operation.label,
                key: "confirm-\(access.operation.rawValue)",
                style: (true, access.operation == .disconnect, !busy),
                action: triggerConfirmed
            )
        }
    }

    private func triggerConfirmed() {
        showConfirmation = false
        let step = pending.map { Step.retry($0.id) } ?? .submit
        Task { await perform(step) }
    }

    @ViewBuilder private var controls: some View {
        if let pending {
            CommitButton("Check access result", key: "check-access", style: (false, false, !busy)) {
                Task { await perform(.check(pending.id)) }
            }
            if pending.original == access.commandFeature.content {
                Button("Retry original access change…") { showConfirmation = true }.disabled(busy)
            }
        } else if !unavailable {
            Button(access.operation.label + "…") { showConfirmation = true }.disabled(busy || checkingOriginal)
        }
    }

    private var confirm: some View {
        Button(access.operation.label, role: access.operation == .disconnect ? .destructive : nil) {
            let step = pending.map { Step.retry($0.id) } ?? .submit
            Task { await perform(step) }
        }
    }

    private func restore() async {
        unavailable = false
        checkingOriginal = true
        defer { checkingOriginal = false }
        do { try await loadPending() }
        catch { issue = ownerIssue(error) }
    }

    private func loadPending() async throws {
        let entry = try await client.featureCommand(for: access.feature)
        pending = entry.map { ($0.id, $0.content) }
    }

    private enum Step {
        case submit, retry(String), check(String)
    }

    private func perform(_ step: Step) async {
        guard !busy, selected() else { return }
        busy = true
        issue = nil
        defer { busy = false }
        do {
            let result = try await send(step)
            if case .committed(let id, let value) = result {
                let message = try access.receipt(value, original: pending?.original)
                try await client.retireFeature(access.feature, commandID: id)
                pending = nil
                if selected() { await committed(message) }
            } else { try await loadPending() }
        } catch let error as ClientError where error.isUnavailableProjection {
            unavailable = true
            try? await loadPending()
        } catch {
            issue = ownerIssue(error)
            try? await loadPending()
        }
    }

    private func send(_ step: Step) async throws -> OwnerResult {
        switch step {
        case .check(let id):
            return try await OwnerResult.recoverFeature(id, target: access.feature, using: client)
        case .retry(let id):
            return try await access.action(using: client, selected: selected)
                .retry(id, using: client, scope: client.currentScope(), feature: access.feature)
        case .submit:
            if let previous = try await client.featureCommand(for: access.feature)?.id { return .pending(previous) }
            return try await access.action(using: client, selected: selected)
                .send(using: client, scope: client.currentScope(), feature: access.commandFeature)
        }
    }
}
