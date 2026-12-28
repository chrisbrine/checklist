import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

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
