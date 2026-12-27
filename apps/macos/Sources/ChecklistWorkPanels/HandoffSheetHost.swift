import ChecklistEvidence
import ChecklistNativeHandoff
import ChecklistStyle
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import SwiftUI

/// Guarded native sheet host for all 3 `HandoffEditForm` intents (`codex`, `manual`, `access`; rows 144-146).
/// Supports Codex, Claude, and Gemini continuation/access; keeps T3 launch and thread-open controls hidden.
package struct HandoffSheetHost: View {
    private let client: ChecklistClient
    private let intent: HandoffFormIntent
    private let entry: FormEntry
    private let close: () -> Void

    @State private var record: WatchValue?
    @State private var loadError: String?
    @State private var loading = true

    package init(
        client: ChecklistClient,
        intent: HandoffFormIntent,
        entry: FormEntry,
        close: @escaping () -> Void
    ) {
        self.client = client
        self.intent = intent
        self.entry = entry
        self.close = close
    }

    private var ticketID: WatchID { WatchID(intent.project.rawValue, intent.task.rawValue) }

    package var body: some View {
        TicketPanelFrame(
            key: record?["key"].string ?? intent.task.rawValue,
            title: sheetTitle,
            entry: entry,
            close: close
        ) {
            VStack(alignment: .leading, spacing: Spacing.group) {
                content
            }
            .frame(minWidth: 480, idealWidth: 560, alignment: .leading)
        }
        .task { await reload() }
    }

    private var sheetTitle: String {
        switch intent.form {
        case .codex: "Codex continuation"
        case .manual: "Continue in another conversation"
        case .access: "Conversation access"
        }
    }

    @ViewBuilder private var content: some View {
        if loading {
            ProgressView("Reading ticket conversations…").controlSize(.small)
        } else if let loadError {
            Text(WorkSecretGuard.redactLog(loadError)).checklistFont(.callout).foregroundStyle(.secondary)
        } else if let record {
            handoffBody(record)
        }
    }

    @ViewBuilder private func handoffBody(_ record: WatchValue) -> some View {
        switch intent.form {
        case .codex:
            if let handoff = CodexHandoff(id: ticketID, record: record) {
                CodexHandoffPanel(handoff: handoff, client: client, selected: { self.record })
            } else {
                Text("Codex fallback draft is only offered after a recorded native Codex start failure on an open ticket.")
                    .checklistFont(.callout).foregroundStyle(.secondary)
            }
        case .manual:
            if let target = NativeTicketTarget(id: ticketID, record: record) {
                ManualContinuationView(target: target, client: client, selected: { self.record })
            } else {
                Text("Continuation instructions are only available for open, unarchived tickets.")
                    .checklistFont(.callout).foregroundStyle(.secondary)
            }
        case .access:
            TicketConversationList(
                ticket: ticketID,
                revision: record["revision"].integer,
                client: client,
                selected: { self.record }
            )
        }
    }

    private func reload() async {
        loading = true
        loadError = nil
        defer { loading = false }
        do {
            let fresh = try await NativeTicketTarget.read(ticketID, using: client)
            try Task.checkCancellation()
            record = fresh
        } catch {
            if !Task.isCancelled { loadError = ownerIssue(error) }
        }
    }
}
