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

/// Summary of an eligible implementation worker (Codex, Claude, Gemini, T3) for display in the Assignee quick panel.
package struct AssignableWorkerRow: Identifiable, Equatable, Sendable {
    package let id: String
    package let label: String
    package let provider: String

    package var displayLabel: String {
        "\(TicketPanelText.plain(label)) · \(provider.capitalized)"
    }
}

/// Quick-panel model for Planned Assignee (row 85 + Gemini routing 5b9f56c7).
/// Offers 2-press "Assign to Me" when unassigned, requires a reason for workers (incl. Gemini) or reassignment,
/// and hands off to the full native `TicketAssignmentSheet` when a saved draft already exists on this Mac.
@MainActor @Observable
package final class AssigneeQuickPanelModel {
    package let session: EditPanelSession
    package private(set) var workers: [AssignableWorkerRow] = []
    package private(set) var loadingWorkers = false
    package private(set) var workersIssue: String?
    package private(set) var hasKeptDraft = false
    private var selectedChoice: TicketAssignmentChoice?
    package var reason = ""

    @ObservationIgnored private var policyWorkers: TicketWorkers?

    package init(session: EditPanelSession) {
        self.session = session
    }

    package var existingAssignment: WatchValue {
        session.target?.record["planned_assignee"] ?? .null
    }

    package var shouldUpgradeToKeptDraftSheet: Bool {
        hasKeptDraft && session.staleMessage == nil && !session.isTrashed && session.target != nil
    }

    package var selectedChoiceName: String? { selectedChoice?.name }

    package var canDirectAssignMe: Bool {
        guard session.canMutate, let target = session.target, !target.locked, !target.archived else { return false }
        return !TicketAssignmentChoice.owner.requiresReason(existingAssignment)
    }

    package var requiresReason: Bool {
        selectedChoice?.requiresReason(existingAssignment) ?? false
    }

    package var reasonLimit: Int { selectedChoice?.reasonLimit ?? 4_000 }

    package var canCommitSelection: Bool {
        guard session.canMutate, let target = session.target, !target.locked, !target.archived,
              let selectedChoice else { return false }
        return (try? EditCommandContract.assignment(target: target, choice: selectedChoice, reason: reason)) != nil
    }

    package func load() async {
        await session.load()
        if let saved = try? await session.makeChannel().readDraft(TicketAssignmentDraft.self, form: .assignment),
           saved.revision.id == session.watchID {
            hasKeptDraft = true
        }
        await loadWorkers()
    }

    package func loadWorkers() async {
        loadingWorkers = true
        workersIssue = nil
        defer { loadingWorkers = false }
        do {
            let loaded = try await TicketWorkers.read(session.watchID, using: session.client)
            policyWorkers = loaded
            workers = loaded.rows.map { AssignableWorkerRow(id: $0.selector, label: $0.label, provider: $0.provider) }
        } catch {
            workersIssue = TicketActionIssue.message(error)
        }
    }

    package func selectOwner() { selectedChoice = .owner; reason = "" }
    package func selectUnassigned() { selectedChoice = .unassigned; reason = "" }

    func finishKeptDraft(notice: String?) {
        // Assignment has no Undo. Closing the sheet can preempt SwiftUI's change callback.
        session.receipts.mirrorSheetNotice(notice, target: session.watchID, undo: nil)
        session.onRefresh()
        session.close()
    }

    package func selectWorker(id: String) -> Bool {
        guard let loaded = policyWorkers,
              let worker = loaded.rows.first(where: { $0.selector.opaqueID == id.opaqueID }) else { return false }
        selectedChoice = .worker(worker, policy: loaded.policy)
        reason = ""
        return true
    }

    /// Two-press direct assignment to Me when the ticket is currently unassigned.
    @discardableResult
    package func commitDirectAssignMe() async -> Bool {
        guard let target = session.target else { return false }
        return await session.submit { try EditCommandContract.assignment(target: target, choice: .owner, reason: "") }
    }

    @discardableResult
    package func commitSelection() async -> Bool {
        guard let target = session.target, let selectedChoice else { return false }
        let text = reason
        return await session.submit { try EditCommandContract.assignment(target: target, choice: selectedChoice, reason: text) }
    }
}

/// Native Planned Assignee quick panel; upgrades seamlessly to `TicketAssignmentSheet` when a saved draft exists.
package struct AssigneeQuickPanelView: View {
    @State private var model: AssigneeQuickPanelModel
    @State private var actionSession = TicketActionSession()
    let entry: CommitEntry

    package init(model: AssigneeQuickPanelModel, entry: CommitEntry = .page) {
        _model = State(initialValue: model)
        self.entry = entry
    }

    package var body: some View {
        if model.shouldUpgradeToKeptDraftSheet, let target = model.session.target {
            keptDraftSheet(target)
        } else {
            quickPanel
        }
    }

    private func keptDraftSheet(_ target: TicketActionTarget) -> some View {
        let context = TicketFormContext(client: model.session.client, target: target, connected: true,
                                        session: actionSession, refresh: { model.finishKeptDraft(notice: actionSession.notice) })
        return TicketAssignmentSheet(context: context, entry: entry)
            .pageStripGuard(entry: entry, scrolls: true)
            .task { await actionSession.observe(target.id, client: model.session.client, connected: true) }
            .onDisappear { actionSession.close() }
            .onChange(of: actionSession.pending?.id) { _, pendingID in
                model.session.receipts.mirrorSheetPending(pendingID, target: target.id)
            }
    }

    private var quickPanel: some View {
        SessionQuickPanel(session: model.session, entry: entry, load: model.load) {
            if !model.session.isTrashed { activeControls }
        }
    }

    @ViewBuilder
    private var activeControls: some View {
        quickChoices
        if let name = model.selectedChoiceName { reasonForm(name) }
    }

    @ViewBuilder
    private var quickChoices: some View {
        if model.canDirectAssignMe {
            CommitButton("Assign to Me", key: "quick-assign-me", entry: entry,
                         style: (true, false, true), action: assignMe)
        } else {
            Button("Me…") { model.selectOwner() }.disabled(!model.session.canMutate)
        }
        Button("Unassigned…") { model.selectUnassigned() }.disabled(!model.session.canMutate)
        if model.loadingWorkers { ProgressView("Checking eligible workers…").controlSize(.small) }
        if let issue = model.workersIssue {
            Text(verbatim: issue).checklistFont(.micro).foregroundStyle(.orange)
            Button("Retry workers", action: retryWorkers)
        }
        workerRows
    }

    @ViewBuilder
    private var workerRows: some View {
        if !model.workers.isEmpty {
            Divider()
            ScrollView { workerList }.frame(maxHeight: 180)
        } else if !model.loadingWorkers {
            Text("No active workers match this ticket’s implementation policy.")
                .checklistFont(.micro).foregroundStyle(.secondary)
        }
    }

    private var workerList: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            ForEach(model.workers) { row in
                Button(row.displayLabel) { _ = model.selectWorker(id: row.id) }
                    .disabled(!model.session.canMutate)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func reasonForm(_ name: String) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Divider()
            Text(verbatim: name).checklistFont(.bodyStrong)
            TextField(model.requiresReason ? "Required assignment reason" : "Assignment reason (optional)",
                      text: $model.reason, axis: .vertical)
                .lineLimit(2...4)
                .textFieldStyle(.roundedBorder)
            Text("Up to \(model.reasonLimit.formatted()) UTF-8 bytes.")
                .checklistFont(.micro).foregroundStyle(.secondary)
            CommitButton("Save assignment", key: "quick-assign-save", entry: entry,
                         style: (true, false, model.canCommitSelection), action: saveSelection)
        }
    }

    private func assignMe() { Task { await model.commitDirectAssignMe() } }
    private func retryWorkers() { Task { await model.loadWorkers() } }
    private func saveSelection() { Task { await model.commitSelection() } }
}
