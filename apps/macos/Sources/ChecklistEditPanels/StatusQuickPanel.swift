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

/// Display row for one directly selectable status in the Status quick panel.
package struct SelectableStatusRow: Identifiable, Equatable, Sendable {
    package let id: String
    package let name: String
    package let category: String
    package let requiresReason: Bool
    package let allowed: Bool
}

/// Quick-panel model for Status, Mark Ready / Back to Draft, Cancel with reason, and Reopen with reason (rows 83, 84, 88).
@MainActor @Observable
package final class StatusQuickPanelModel {
    package let session: EditPanelSession
    private var statuses: [TicketChoice] = []
    package private(set) var loadingStatuses = false
    package private(set) var taxonomyIssue: String?
    private var pendingTransition: TicketTransition?
    package var reason = ""

    package init(session: EditPanelSession) {
        self.session = session
    }

    package var isDraft: Bool { session.target?.record["readiness"].string == "draft" }

    package var draftBriefMissing: Bool {
        let brief = session.target?.record["brief"].string?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return isDraft && brief.isEmpty
    }

    package var canShowReadiness: Bool {
        guard let target = session.target else { return false }
        return !target.archived && !target.closed && !target.superseded
    }

    package var canToggleReadiness: Bool {
        session.canMutate && canShowReadiness && (!isDraft || !draftBriefMissing)
    }

    package var canCancel: Bool {
        guard session.canMutate, let target = session.target else { return false }
        return TicketTransition.cancel.allowed(target)
    }

    package var canReopen: Bool {
        guard session.canMutate, let target = session.target else { return false }
        return TicketTransition.reopen.allowed(target)
    }

    package var statusRows: [SelectableStatusRow] {
        statuses.map { choice in
            let transition = TicketTransition.selected(choice)
            let allowed = session.canMutate && (session.target.map { transition.allowed($0) } ?? false)
            let needsReason = session.target.map { transition.requiresReason($0) } ?? true
            return SelectableStatusRow(
                id: choice.selector,
                name: TicketPanelText.plain(choice.name),
                category: choice.category,
                requiresReason: needsReason,
                allowed: allowed
            )
        }
    }

    package var pendingReasonHeading: String? {
        guard let pendingTransition else { return nil }
        switch pendingTransition {
        case .cancel: return "Cancel ticket"
        case .reopen: return "Reopen in Queued"
        case .selected(let choice): return "Move to \(TicketPanelText.plain(choice.name))"
        }
    }

    package var pendingConfirmLabel: String {
        switch pendingTransition {
        case .cancel: "Confirm cancel"
        case .reopen: "Confirm reopen"
        case .selected(let choice): "Move to \(TicketPanelText.plain(choice.name))"
        case nil: "Confirm"
        }
    }

    package var isPendingDestructive: Bool { pendingTransition == .cancel }

    package var canConfirmReasonTransition: Bool {
        guard session.canMutate, let target = session.target, let pendingTransition else { return false }
        return (try? pendingTransition.command(for: target, reason: reason)) != nil
    }

    package func load() async {
        await session.load()
        await loadStatuses()
    }

    package func loadStatuses() async {
        loadingStatuses = true
        taxonomyIssue = nil
        defer { loadingStatuses = false }
        do {
            let rows = try await TicketChoice.readTaxonomy(session.watchID, using: session.client, key: "statuses")
            statuses = rows.filter(\.directlySelectable)
        } catch {
            taxonomyIssue = TicketActionIssue.message(error)
        }
    }

    @discardableResult
    package func commitReadiness(ready: Bool) async -> Bool {
        guard let target = session.target else { return false }
        return await session.submit { try EditCommandContract.readiness(target: target, ready: ready) }
    }

    /// Commits a directly selectable status by ID (two presses when no reason is needed).
    @discardableResult
    package func commitStatus(id: String, reason text: String = "") async -> Bool {
        guard let target = session.target,
              let choice = statuses.first(where: { $0.selector.opaqueID == id.opaqueID }) else { return false }
        let transition = TicketTransition.selected(choice)
        if transition.requiresReason(target), text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            pendingTransition = transition
            reason = ""
            return false
        }
        return await session.submit { try transition.command(for: target, reason: text) }
    }

    package func beginStatus(id: String) {
        guard let choice = statuses.first(where: { $0.selector.opaqueID == id.opaqueID }) else { return }
        pendingTransition = .selected(choice)
        reason = ""
    }

    package func beginCancel() { pendingTransition = .cancel; reason = "" }
    package func beginReopen() { pendingTransition = .reopen; reason = "" }
    package func clearPendingReason() { pendingTransition = nil; reason = "" }

    @discardableResult
    package func commitCancel(reason text: String) async -> Bool {
        guard let target = session.target else { return false }
        return await session.submit { try TicketTransition.cancel.command(for: target, reason: text) }
    }

    @discardableResult
    package func commitReopen(reason text: String) async -> Bool {
        guard let target = session.target else { return false }
        return await session.submit { try TicketTransition.reopen.command(for: target, reason: text) }
    }

    @discardableResult
    package func commitPendingReasonTransition() async -> Bool {
        guard let target = session.target, let pendingTransition else { return false }
        let text = reason
        return await session.submit { try pendingTransition.command(for: target, reason: text) }
    }
}

/// Two-press native Status & Readiness quick panel.
package struct StatusQuickPanelView: View {
    @State private var model: StatusQuickPanelModel
    let entry: CommitEntry

    package init(model: StatusQuickPanelModel, entry: CommitEntry = .page) {
        _model = State(initialValue: model)
        self.entry = entry
    }

    package var body: some View {
        SessionQuickPanel(session: model.session, entry: entry, load: model.load) {
            if !model.session.isTrashed { activeControls }
        }
    }

    @ViewBuilder
    private var activeControls: some View {
        readinessRow
        statusChoices
        if let heading = model.pendingReasonHeading { reasonSection(heading) }
    }

    @ViewBuilder
    private var readinessRow: some View {
        if model.canShowReadiness {
            readinessContent
        }
    }

    private var readinessContent: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            CommitButton(model.isDraft ? "Mark Ready" : "Mark Draft", key: "quick-readiness", entry: entry,
                         style: (model.isDraft, false, model.canToggleReadiness), action: toggleReadiness)
            if model.draftBriefMissing {
                Text("Write a brief before marking this ticket Ready.")
                    .checklistFont(.micro).foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder
    private var statusChoices: some View {
        if model.loadingStatuses { ProgressView("Loading statuses…").controlSize(.small) }
        if let issue = model.taxonomyIssue {
            Text(verbatim: issue).checklistFont(.micro).foregroundStyle(.orange)
            Button("Retry statuses", action: retryStatuses)
        }
        ScrollView { statusListRows }.frame(maxHeight: 220)
    }

    private var statusListRows: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            ForEach(model.statusRows) { row in statusButton(row) }
            if model.canCancel {
                Button("Cancel Ticket…") { model.beginCancel() }
            }
            if model.canReopen {
                Button("Reopen in Queued…") { model.beginReopen() }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder
    private func statusButton(_ row: SelectableStatusRow) -> some View {
        if row.requiresReason {
            Button("\(row.name)…") { model.beginStatus(id: row.id) }.disabled(!row.allowed)
        } else {
            CommitButton(row.name, key: "quick-status-\(row.id)", entry: entry,
                         style: (false, false, row.allowed)) { commitDirectStatus(row.id) }
        }
    }

    private func reasonSection(_ heading: String) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Divider()
            Text(verbatim: heading).checklistFont(.bodyStrong)
            TextField("Required reason", text: $model.reason, axis: .vertical)
                .lineLimit(2...5)
                .textFieldStyle(.roundedBorder)
            reasonButtons
        }
    }

    private var reasonButtons: some View {
        HStack(spacing: Spacing.small) {
            CommitButton(model.pendingConfirmLabel, key: "quick-status-confirm", entry: entry,
                         style: (true, model.isPendingDestructive, model.canConfirmReasonTransition),
                         action: confirmReason)
            Button("Back") { model.clearPendingReason() }
        }
    }

    private func toggleReadiness() { Task { await model.commitReadiness(ready: model.isDraft) } }
    private func retryStatuses() { Task { await model.loadStatuses() } }
    private func commitDirectStatus(_ id: String) { Task { await model.commitStatus(id: id) } }
    private func confirmReason() { Task { await model.commitPendingReasonTransition() } }
}
