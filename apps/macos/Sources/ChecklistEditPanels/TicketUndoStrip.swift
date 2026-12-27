import ChecklistGroups
import ChecklistOwner
import ChecklistStyle
import ChecklistTicketActions
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import Foundation
import Observation
import SwiftUI

/// Which command journal namespace owns an uncertain receipt shown in the Undo strip.
package enum TicketReceiptOrigin: Equatable, Sendable {
    case ticketAction
    case primaryEpic
}

/// Outcome shown in the bottom native Undo/receipt strip after a T5 ticket change.
package enum TicketEditReceipt: Equatable, Sendable {
    case committed(target: WatchID, message: String, undoLabel: String?, expiresAt: TimeInterval)
    case uncertain(target: WatchID, commandID: String, message: String)
    case refused(target: WatchID, intent: TicketIntent?, message: String)

    package var target: WatchID {
        switch self {
        case .committed(let target, _, _, _), .uncertain(let target, _, _), .refused(let target, _, _):
            return target
        }
    }

    package var undoLabel: String? {
        guard case .committed(_, _, let label, _) = self else { return nil }
        return label
    }
}

/// Shared store backing the native Undo & receipt strip (8-second undo window extended while hovered or focused).
/// Row 88 preserved: only status transitions from Queued/Canceled and Archive produce an Undo mutation; never Trash.
@MainActor @Observable
package final class TicketEditReceiptStore {
    package static let undoWindowSeconds: TimeInterval = 8.0

    private let clock: () -> TimeInterval
    package private(set) var current: TicketEditReceipt?
    @ObservationIgnored private var activeUndo: TicketMutation?
    @ObservationIgnored private var uncertainOrigin: TicketReceiptOrigin = .ticketAction
    package var isHovered = false
    package var isFocused = false

    package init(clock: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        self.clock = clock
    }

    package var isVisible: Bool {
        guard let current else { return false }
        if case .committed(_, _, _, let expiresAt) = current {
            return isHovered || isFocused || clock() < expiresAt
        }
        return true
    }

    package var remainingWindow: TimeInterval? {
        guard case .committed(_, _, _, let expiresAt) = current else { return nil }
        return max(0, expiresAt - clock())
    }

    func recordCommitted(target: WatchID, message: String, undo: TicketMutation?) {
        let verifiedUndo = Self.permittedUndo(undo)
        activeUndo = verifiedUndo
        uncertainOrigin = .ticketAction
        let label = verifiedUndo.map { $0.method == .archive ? "Undo archive" : "Undo" }
        current = .committed(target: target, message: TicketPanelText.plain(message),
                             undoLabel: label, expiresAt: clock() + Self.undoWindowSeconds)
    }

    package func recordUncertain(
        target: WatchID,
        commandID: String,
        origin: TicketReceiptOrigin = .ticketAction
    ) {
        activeUndo = nil
        uncertainOrigin = origin
        current = .uncertain(target: target, commandID: commandID,
                             message: "It is not certain that this change arrived.")
    }

    func mirrorSheetNotice(_ text: String?, target: WatchID, undo: TicketMutation?) {
        guard let text else { return }
        recordCommitted(target: target, message: text, undo: undo)
    }

    func mirrorSheetPending(_ pendingID: String?, target: WatchID) {
        guard let pendingID else { return }
        recordUncertain(target: target, commandID: pendingID)
    }

    package func recordRefused(target: WatchID, intent: TicketIntent?, message: String) {
        activeUndo = nil
        uncertainOrigin = .ticketAction
        current = .refused(target: target, intent: intent, message: TicketPanelText.plain(message))
    }

    package func dismiss() {
        current = nil
        activeUndo = nil
        uncertainOrigin = .ticketAction
    }

    package func expireIfElapsed() {
        if !isVisible { dismiss() }
    }

    /// Executes the active Undo mutation against the live server; refuses stale revision or locked ticket before admission.
    @discardableResult
    package func performUndo(using client: ChecklistClient, onRefresh: @escaping () -> Void = {}) async -> Bool {
        guard case .committed(let target, _, _, _) = current, let undo = activeUndo else { return false }
        let channel = TicketActionChannel(client: client, screen: target, active: { true })
        do {
            let fresh = try await TicketRevision.fetch(target, using: client)
            guard fresh.revision == undo.revision, !fresh.locked, fresh.unavailable == nil else {
                recordRefused(target: target, intent: nil, message: TicketActionIssue.stale.localizedDescription)
                return false
            }
            let result = try await channel.send(undo)
            return try await settleUndo(result, undo: undo, target: target, channel: channel, onRefresh: onRefresh)
        } catch {
            recordRefused(target: target, intent: nil, message: TicketActionIssue.message(error))
            return false
        }
    }

    /// Retries an uncertain pending command using its original `command_id` (single admission).
    /// Handles both `TicketActionChannel` scopes and Primary Epic `GroupMutationState` (`group:<digest>`) scopes.
    @discardableResult
    package func checkReceipt(using client: ChecklistClient, onRefresh: @escaping () -> Void = {}) async -> Bool {
        guard case .uncertain(let target, _, _) = current else { return false }
        if uncertainOrigin == .primaryEpic {
            return await checkPrimaryEpicReceipt(target: target, using: client, onRefresh: onRefresh)
        }
        let channel = TicketActionChannel(client: client, screen: target, active: { true })
        do {
            if let pending = try await channel.pending() {
                let result = try await channel.send(pending.command, retryID: pending.id)
                return try await settleUndo(result, undo: pending.command, target: target, channel: channel, onRefresh: onRefresh)
            }
            if await hasPendingPrimaryEpic(target: target, using: client) {
                return await checkPrimaryEpicReceipt(target: target, using: client, onRefresh: onRefresh)
            }
            dismiss()
            onRefresh()
            return true
        } catch {
            recordRefused(target: target, intent: nil, message: TicketActionIssue.message(error))
            return false
        }
    }

    private func hasPendingPrimaryEpic(target: WatchID, using client: ChecklistClient) async -> Bool {
        let mutation = GroupMutationState(
            using: GroupGateway(client: client, project: target.project),
            feature: "move-ticket:" + target.id
        )
        return (try? await client.featureCommand(for: mutation.draftScope)) != nil
    }

    private func checkPrimaryEpicReceipt(
        target: WatchID,
        using client: ChecklistClient,
        onRefresh: @escaping () -> Void
    ) async -> Bool {
        let mutation = GroupMutationState(
            using: GroupGateway(client: client, project: target.project),
            feature: "move-ticket:" + target.id
        )
        await mutation.restore()
        guard (try? await client.featureCommand(for: mutation.draftScope)) != nil else {
            dismiss()
            onRefresh()
            return true
        }
        if await mutation.recover(retry: true, clearDraft: false) != nil {
            recordCommitted(target: target, message: "Primary Epic updated.", undo: nil)
            onRefresh()
            return true
        }
        if let remaining = try? await client.featureCommand(for: mutation.draftScope) {
            recordUncertain(target: target, commandID: remaining.id, origin: .primaryEpic)
        } else {
            recordRefused(target: target, intent: nil, message: "Could not confirm the Primary Epic move.")
        }
        return false
    }

    private func settleUndo(
        _ result: OwnerResult,
        undo: TicketMutation,
        target: WatchID,
        channel: TicketActionChannel,
        onRefresh: () -> Void
    ) async throws -> Bool {
        switch result {
        case .pending(let id):
            recordUncertain(target: target, commandID: id)
            return false
        case let .committed(id, value):
            let effect = try await channel.finish(id, command: undo, result: value)
            if case let .changed(nextUndo, notice) = effect {
                recordCommitted(target: target, message: notice, undo: nextUndo)
                onRefresh()
            }
            return true
        }
    }

    private static func permittedUndo(_ undo: TicketMutation?) -> TicketMutation? {
        guard let undo else { return nil }
        guard undo.method == .transition || undo.method == .archive else { return nil }
        return undo
    }
}

/// Native bottom Undo / uncertain-receipt / refusal strip (rows 86, 88).
package struct TicketUndoStripView: View {
    let store: TicketEditReceiptStore
    let client: ChecklistClient
    let entry: CommitEntry
    let onShowAgain: (TicketIntent) -> Void
    let onRefresh: () -> Void

    @State private var busy = false
    @FocusState private var stripFocused: Bool

    package init(
        store: TicketEditReceiptStore,
        client: ChecklistClient,
        entry: CommitEntry = .page,
        onShowAgain: @escaping (TicketIntent) -> Void = { _ in },
        onRefresh: @escaping () -> Void = {}
    ) {
        self.store = store
        self.client = client
        self.entry = entry
        self.onShowAgain = onShowAgain
        self.onRefresh = onRefresh
    }

    private var expiryKey: String {
        guard case .committed(let target, let msg, _, let exp) = store.current else { return "none" }
        return "\(target.id):\(msg):\(exp):\(store.isHovered):\(store.isFocused)"
    }

    package var body: some View {
        if store.isVisible, let receipt = store.current {
            stripBar(receipt)
        }
    }

    private func stripBar(_ receipt: TicketEditReceipt) -> some View {
        HStack(spacing: Spacing.control) {
            receiptContent(receipt)
            Spacer(minLength: Spacing.small)
            Button("Dismiss") { store.dismiss() }.buttonStyle(.borderless)
        }
        .padding(.horizontal, Spacing.section)
        .padding(.vertical, Spacing.small)
        .background(Card.background)
        .pageStripGuard(entry: entry, scrolls: false)
        .focused($stripFocused)
        .onHover { store.isHovered = $0 }
        .onChange(of: stripFocused) { _, focused in store.isFocused = focused }
        .task(id: expiryKey) { await waitForExpiry() }
    }

    private func waitForExpiry() async {
        guard !store.isHovered, !store.isFocused, let remaining = store.remainingWindow else { return }
        if remaining > 0 { try? await Task.sleep(for: .seconds(remaining)) }
        guard !Task.isCancelled else { return }
        store.expireIfElapsed()
    }

    @ViewBuilder
    private func receiptContent(_ receipt: TicketEditReceipt) -> some View {
        switch receipt {
        case .committed(_, let message, let undoLabel, _):
            committedView(message: message, undoLabel: undoLabel)
        case .uncertain(_, _, let message):
            uncertainView(message: message)
        case .refused(_, let intent, let message):
            refusedView(intent: intent, message: message)
        }
    }

    @ViewBuilder
    private func committedView(message: String, undoLabel: String?) -> some View {
        Text(verbatim: message).checklistFont(.callout)
        if let label = undoLabel {
            CommitButton(label, key: "strip-undo", entry: entry, style: (false, false, !busy), action: triggerUndo)
        }
    }

    @ViewBuilder
    private func uncertainView(message: String) -> some View {
        Text(verbatim: message).checklistFont(.callout).foregroundStyle(.orange)
        CommitButton("Check receipt", key: "strip-check-receipt", entry: entry,
                     style: (true, false, !busy), action: triggerCheckReceipt)
    }

    @ViewBuilder
    private func refusedView(intent: TicketIntent?, message: String) -> some View {
        Text(verbatim: message).checklistFont(.callout).foregroundStyle(.orange)
        if let intent {
            Button("Show again") { onShowAgain(intent) }.buttonStyle(.link)
        }
    }

    private func triggerUndo() { Task { await runUndo() } }
    private func triggerCheckReceipt() { Task { await runCheckReceipt() } }

    private func runUndo() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        _ = await store.performUndo(using: client, onRefresh: onRefresh)
    }

    private func runCheckReceipt() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        _ = await store.checkReceipt(using: client, onRefresh: onRefresh)
    }
}
