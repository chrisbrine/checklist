import ChecklistOwner
import ChecklistStyle
import ChecklistTicketActions
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import Foundation
import SwiftUI

/// Hosts the native `TicketEditor`, `TicketRelationSheet`, and `TicketArchiveSheet` for `ticket_form` intents.
/// Fetches the live ticket on appear (zero signatures), checks revision equality, attaches one shared `StripGuard`
/// when `entry == .page`, and preserves prior auto-preview behavior when `entry == .native` (rows 81, 86, 87, 91).
package struct TicketActionFormHost: View {
    let client: ChecklistClient
    let request: TicketFormIntent
    let entry: CommitEntry
    let receipts: TicketEditReceiptStore
    let onRefresh: () -> Void
    let onOpenTicket: (WatchID) -> Void
    let close: () -> Void

    @State private var actionSession = TicketActionSession()
    @State private var target: TicketActionTarget?
    @State private var loading = true
    @State private var loadIssue: String?
    @State private var staleMessage: String?

    private var watchID: WatchID { WatchID(request.target.project.rawValue, request.target.id.rawValue) }
    private var displayedVersion: Int64? { Int64(request.target.revision.rawValue) }

    package var body: some View {
        Group {
            if let staleMessage {
                staleView(staleMessage)
            } else if let target {
                mountedSheet(for: target)
            } else if let loadIssue {
                errorView(loadIssue)
            } else {
                loadingView
            }
        }
        .pageStripGuard(entry: entry, scrolls: true)
        .task(id: watchID) { await loadTicket() }
        .onDisappear { actionSession.close() }
        .onChange(of: actionSession.notice) { _, latest in mirrorNotice(latest) }
        .onChange(of: actionSession.pending?.id) { _, pendingID in
            if let pendingID { receipts.recordUncertain(target: watchID, commandID: pendingID) }
        }
    }

    @ViewBuilder
    private func mountedSheet(for target: TicketActionTarget) -> some View {
        let context = TicketFormContext(client: client, target: target, connected: true,
                                        session: actionSession, refresh: handleCommittedRefresh)
        switch request.form {
        case .title:
            TicketEditor(context: context, focus: .title, entry: entry)
        case .brief:
            TicketEditor(context: context, focus: .brief, entry: entry)
        case .acceptance:
            TicketEditor(context: context, focus: .acceptance, entry: entry)
        case .links:
            TicketRelationSheet(context: context, open: onOpenTicket, entry: entry)
        case .archive:
            TicketArchiveSheet(context: context, entry: entry)
        }
    }

    private var loadingView: some View {
        EditPanelShell(key: request.target.id.rawValue, title: "Ticket", entry: entry, close: close) {
            ProgressView("Reading ticket…").controlSize(.small)
        }
    }

    private func staleView(_ message: String) -> some View {
        EditPanelShell(key: request.target.id.rawValue, title: "Ticket changed", entry: entry, close: close) {
            Text(verbatim: message).checklistFont(.callout).foregroundStyle(.orange)
        }
    }

    private func errorView(_ message: String) -> some View {
        EditPanelShell(key: request.target.id.rawValue, title: "Ticket unavailable", entry: entry, close: close) {
            errorContent(message)
        }
    }

    private func errorContent(_ message: String) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text(verbatim: message).checklistFont(.callout).foregroundStyle(.orange)
            Button("Retry", action: retryLoad)
        }
    }

    private func retryLoad() { Task { await loadTicket() } }

    private func loadTicket() async {
        loading = true
        loadIssue = nil
        staleMessage = nil
        defer { loading = false }
        await actionSession.observe(watchID, client: client, connected: true)
        do {
            let fresh = try await TicketRevision.fetch(watchID, using: client)
            if let expected = displayedVersion, fresh.revision?.version != expected {
                staleMessage = TicketActionIssue.stale.localizedDescription
                return
            }
            target = fresh
        } catch {
            loadIssue = TicketActionIssue.message(error)
        }
    }

    private func handleCommittedRefresh() {
        onRefresh()
        Task {
            if let refreshed = try? await TicketRevision.fetch(watchID, using: client) {
                target = refreshed
            }
        }
    }

    private func mirrorNotice(_ text: String?) {
        guard let text else { return }
        receipts.recordCommitted(target: watchID, message: text, undo: actionSession.undo)
    }
}
