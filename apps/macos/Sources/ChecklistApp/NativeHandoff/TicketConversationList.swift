import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

package struct TicketConversationList: View {
    let ticket: WatchID
    let revision: Int64?
    let client: ChecklistClient
    let selected: @MainActor () -> WatchValue?

    package init(ticket: WatchID, revision: Int64?, client: ChecklistClient, selected: @escaping @MainActor () -> WatchValue?) {
        (self.ticket, self.revision, self.client, self.selected) = (ticket, revision, client, selected)
    }

    @State private var sessions: [TicketConversation]?
    @State private var readID: UUID?
    @State private var issue: String?
    @State private var notice: String?
    @State private var visible = false
    @State private var opening = false

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.row) {
            heading
            rows
            if let issue { Text(issue).checklistFont(.caption).foregroundStyle(.secondary) }
            if let notice { Text(notice).checklistFont(.caption).foregroundStyle(.secondary) }
        }
        .checklistCard(padding: Spacing.control)
        .task(id: revision) { await refresh() }
        .onAppear { visible = true }
        .onDisappear { visible = false }
    }

    private var heading: some View {
        HStack {
            Text("Linked conversations").checklistFont(.captionStrong)
            Spacer()
            Button("Refresh") { Task { await refresh() } }.disabled(readID != nil)
        }
    }

    @ViewBuilder private var rows: some View {
        if let sessions {
            if sessions.isEmpty {
                Text("No linked conversations were returned.").checklistFont(.callout).foregroundStyle(.secondary)
            }
            ForEach(sessions) { session in
                conversation(session)
            }
        } else if readID != nil {
            ProgressView("Reading linked conversations…").controlSize(.small)
        }
    }

    private func conversation(_ session: TicketConversation) -> some View {
        VStack(alignment: .leading, spacing: Spacing.compact) {
            let provider = ContinuationProvider(rawValue: session.provider)
            LabeledContent(session.label, value: provider?.title ?? session.provider).checklistFont(.bodyStrong)
            let handler = selected().map { session.isCurrentHandler(for: ticket, record: $0) } ?? false
            Text(handler ? "Current handler · \(session.state.capitalized)" : session.state.capitalized)
                .checklistFont(.caption)
            Text(session.proofLabel).checklistFont(.caption)
            if session.binding == "exclusive_stdio" { Text("Exclusive provider channel").checklistFont(.caption) }
            DisclosureGroup("Session details") { sessionDetails(session) }.checklistFont(.caption)
            if let address = session.readinessAddress {
                ConversationReadinessView(address: address, provider: session.provider, client: client,
                                          selected: { visible && stillSelected }).id(address)
            }
            if let provider, provider.bundleID != nil { openAppButton(provider, session: session) }
            if let access = session.access {
                ConversationAccessControls(access: access, client: client, selected: { visible && stillSelected }) {
                    notice = $0
                    await refresh()
                }
            } else {
                Text("No exact connection control is available for this session.")
                    .checklistFont(.caption).foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func sessionDetails(_ session: TicketConversation) -> some View {
        VStack(alignment: .leading, spacing: Spacing.compact) {
            LabeledContent("Session ID", value: session.id.rawValue)
            LabeledContent("Authorization generation", value: session.generation.rawValue)
            if let lastSeen = session.lastSeen { LabeledContent("Last seen", value: lastSeen) }
        }.textSelection(.enabled)
    }

    private func openAppButton(_ provider: ContinuationProvider, session: TicketConversation) -> some View {
        CommitButton("Open \(provider.title) app", key: "open-\(session.id.rawValue)", style: (false, false, !opening)) {
            Task { await openApp(provider, session: session) }
        }
    }

    private func openApp(_ provider: ContinuationProvider, session: TicketConversation) async {
        guard visible, stillSelected, !opening else { return }
        opening = true
        issue = nil
        defer { opening = false }
        do {
            let current = try await TicketConversation.read(ticket, using: client)
            let matched = current.contains { $0.id == session.id && $0.generation == session.generation &&
                $0.revision == session.revision && $0.provider == provider.rawValue }
            guard matched, visible, stillSelected else { throw WatchIssue.changed }
            try await NativeApplication.open(provider)
        } catch let error as NativeApplication.Issue { issue = error.localizedDescription }
        catch { issue = ownerIssue(error) }
    }

    private var stillSelected: Bool {
        guard let current = selected(), NativeTicketTarget.matches(ticket, current) else { return false }
        return current["revision"].integer == revision
    }

    private func refresh() async {
        guard stillSelected else { return }
        let token = UUID()
        readID = token
        sessions = nil
        issue = nil
        defer { if readID == token { readID = nil } }
        do {
            let scope = try await client.currentScope()
            let result = try await TicketConversation.read(ticket, using: client)
            guard try await client.currentScope() == scope else { throw WatchIssue.changed }
            guard readID == token, visible, stillSelected, !Task.isCancelled else { return }
            sessions = result
        } catch {
            guard readID == token, visible, stillSelected, !Task.isCancelled else { return }
            issue = ownerIssue(error)
        }
    }
}
