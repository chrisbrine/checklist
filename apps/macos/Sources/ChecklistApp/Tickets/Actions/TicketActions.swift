import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

public struct TicketActions: View {
    let client: ChecklistClient
    let target: TicketActionTarget
    let connected: Bool
    let refresh: () -> Void
    let open: (WatchID) -> Void

    @State private var session = TicketActionSession()
    @State private var sheet: TicketActionsSheet?

    public init(
        client: ChecklistClient, target: TicketActionTarget, connected: Bool,
        refresh: @escaping () -> Void, open: @escaping (WatchID) -> Void
    ) {
        self.client = client
        self.target = target
        self.connected = connected
        self.refresh = refresh
        self.open = open
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            menuRow
            TicketActionFeedback(context: actionContext)
        }
        .task(id: ObservationKey(client: ObjectIdentifier(client), id: target.id, connected: connected)) {
            await session.observe(target.id, client: client, connected: connected)
        }
        .onDisappear { session.close() }
        .onChange(of: target.id) { _, _ in sheet = nil }
        .sheet(item: $sheet, content: actionSheet)
    }

    private var actionContext: TicketFormContext {
        TicketFormContext(client: client, target: target, connected: connected, session: session, refresh: refresh)
    }

    private var menuRow: some View {
        HStack(spacing: Spacing.control) {
            Menu("Ticket actions", systemImage: "ellipsis.circle") {
                Button("Edit title, brief & acceptance…") { sheet = .edit }
                Button("Status & readiness…") { sheet = .status }
                Button("Assign…") { sheet = .assignment }
                    .disabled(target.locked || target.archived)
                Button("Manage related tickets…") { sheet = .relations }
                Divider()
                Button(target.archived ? "Unarchive…" : "Archive…") { sheet = .archive }
                    .disabled(target.locked)
            }
            .menuStyle(.borderlessButton)
            .disabled(!actionContext.canWrite)
            if let id = target.canonical {
                Button("Open canonical ticket", systemImage: "arrow.right.circle") { open(id) }
                    .buttonStyle(.link)
            }
        }
    }

    @ViewBuilder private func actionSheet(_ sheet: TicketActionsSheet) -> some View {
        let context = actionContext
        switch sheet {
        case .edit: TicketEditor(context: context)
        case .status: TicketStatusSheet(context: context)
        case .assignment: TicketAssignmentSheet(context: context)
        case .archive: TicketArchiveSheet(context: context)
        case .relations: TicketRelationSheet(context: context, open: open)
        }
    }
}

private struct ObservationKey: Equatable {
    let client: ObjectIdentifier
    let id: WatchID
    let connected: Bool
}

private enum TicketActionsSheet: String, Identifiable {
    case edit, status, assignment, archive, relations

    var id: Self { self }
}

@MainActor
package struct TicketFormContext {
    package let client: ChecklistClient
    package let target: TicketActionTarget
    package let connected: Bool
    package let session: TicketActionSession
    package let refresh: () -> Void

    package init(client: ChecklistClient, target: TicketActionTarget, connected: Bool,
                 session: TicketActionSession, refresh: @escaping () -> Void) {
        (self.client, self.target, self.connected, self.session, self.refresh) = (client, target, connected, session, refresh)
    }

    package var canWrite: Bool { connected && target.unavailable == nil && !session.blocked }
    package var channel: TicketActionChannel { session.makeChannel(client, id: target.id) }

    package func run(_ mutation: TicketMutation) {
        guard canWrite else { return }
        session.run(mutation, channel: channel, finished: refresh)
    }

    package func run(_ mutation: () throws -> TicketMutation) {
        guard canWrite else { return }
        do { run(try mutation()) }
        catch { session.display(error) }
    }

    package func retry() {
        session.retry(channel: channel, finished: refresh)
    }

    package func undo(_ change: TicketMutation) {
        guard target.revision == change.revision, !target.locked else { return }
        run(change)
    }
}

package struct TicketActionFeedback: View {
    let context: TicketFormContext

    package init(context: TicketFormContext) {
        self.context = context
    }

    package var body: some View {
        let session = context.session
        if let issue = session.issue {
            Text(issue).checklistFont(.micro).foregroundStyle(.orange).textSelection(.enabled)
        }
        if session.busy {
            ProgressView("Checking ticket action…").controlSize(.small)
        } else if session.pending != nil {
            CommitButton("Check receipt", key: "check-pending",
                         style: (false, false, context.connected), action: context.retry)
        } else if let notice = session.notice {
            Text(notice).checklistFont(.micro).foregroundStyle(.secondary)
            if let undo = session.undo, context.target.revision == undo.revision, !context.target.locked {
                CommitButton(undo.method == .archive ? "Undo archive" : "Undo status change", key: "undo-action",
                             style: (false, false, context.canWrite)) { context.undo(undo) }
            }
        }
    }
}

struct TicketSheetFrame<Content: View>: View {
    let title: String
    let context: TicketFormContext
    @ViewBuilder let content: Content
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            heading(title)
            ScrollView { content.frame(maxWidth: .infinity, alignment: .leading) }
                .defaultScrollAnchor(.top)
            TicketActionFeedback(context: context)
            HStack {
                Spacer()
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction).disabled(context.session.busy)
            }
        }
        .padding(Spacing.section)
        .frame(minWidth: 460, idealWidth: 520, minHeight: 290, idealHeight: 490)
        .interactiveDismissDisabled(context.session.busy)
    }
}
