import ChecklistOwner
import ChecklistStyle
import SwiftUI

package struct AgentPanelContent {
    let session: AgentSession
    let overview: AgentSessionOverview?
    let issue: String?
    let loading: Bool
    package init(session: AgentSession, overview: AgentSessionOverview?, issue: String?, loading: Bool) {
        self.session = session
        self.overview = overview
        self.issue = issue
        self.loading = loading
    }
}

package struct AgentSessionPanel<Received: View>: View {
    let content: AgentPanelContent
    let actions: AgentPanelActions
    let focus: FocusState<AgentRosterFocus?>.Binding
    @ViewBuilder let received: () -> Received

    package init(content: AgentPanelContent, actions: AgentPanelActions,
                 focus: FocusState<AgentRosterFocus?>.Binding, @ViewBuilder received: @escaping () -> Received) {
        self.content = content
        self.actions = actions
        self.focus = focus
        self.received = received
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
            Divider()
            ScrollView { detailContent }
        }
        .accessibilityIdentifier("Agent.overview")
    }

    private var detailContent: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            if content.loading { ProgressView("Loading session…").controlSize(.small) }
            if let issue = content.issue { Text(issue).foregroundStyle(.secondary) }
            if let overview = content.overview { details(overview) }
            received()
        }
        .padding(Spacing.section)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var session: AgentSession { content.session }

    private var header: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: Spacing.tight) {
                    Text(session.label).checklistFont(.title).accessibilityAddTraits(.isHeader)
                    Text(session.providerAndModel).checklistFont(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Button("Close overview", systemImage: "xmark", action: actions.close)
                    .labelStyle(.iconOnly).buttonStyle(.borderless)
                    .keyboardShortcut(.cancelAction)
                    .focusable()
                    .focused(focus, equals: .close)
                    .accessibilityIdentifier("Agent.closeOverview")
            }
            HStack {
                Button("Current work", action: actions.currentWork).disabled(!actions.available)
                Button("Send note") { actions.sendNote?() }.disabled(!actions.available || actions.sendNote == nil)
            }
        }
        .padding(Spacing.section)
    }

    private func details(_ overview: AgentSessionOverview) -> some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            identity(overview)
            work(overview.agent.work)
        }
    }

    private func identity(_ overview: AgentSessionOverview) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            LabeledContent("Computer", value: overview.computer.label)
            if overview.computer.platform == "macos" { LabeledContent("Platform", value: "macOS") }
            if overview.computer.platform == "linux" { LabeledContent("Platform", value: "Linux") }
            if let seen = overview.computer.lastSeen { AgentTimestamp(value: seen, prefix: "Computer last seen") }
            if let request = actions.computerAction { computerControls(request) }
            LabeledContent("Projects", value: overview.projects.map(\.name).joined(separator: ", "))
            LabeledContent("State", value: overview.agent.active ? "Active" : "Quiet")
            AgentTimestamp(value: session.startedAt, prefix: "Started")
            AgentTimestamp(value: session.lastSeen, prefix: "Last seen")
            if let stated = overview.agent.statedRole {
                LabeledContent("Stated role", value: label(stated.role))
                if let note = stated.note { Text(note).foregroundStyle(.secondary) }
                AgentTimestamp(value: stated.statedAt, prefix: "Stated")
            }
        }
        .checklistFont(.callout)
    }

    private func computerControls(_ request: @escaping (AgentComputerAction.Kind) -> Void) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Button("Give full access…") { request(.grantFull) }
            Button("Revoke computer…", role: .destructive) { request(.revoke) }
        }
    }

    private func work(_ items: [AgentWorkItem]) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("Work").checklistFont(.sectionTitle).accessibilityAddTraits(.isHeader)
            if items.isEmpty {
                Text("No current work").foregroundStyle(.secondary).checklistFont(.callout)
            }
            ForEach(Array(items.enumerated()), id: \.offset) { _, item in
                workButton(item)
            }
        }
    }

    private func workButton(_ item: AgentWorkItem) -> some View {
        Button {
            actions.open(item)
        } label: {
            HStack {
                AgentWorkLabel(work: item)
                Spacer()
                Image(systemName: "arrow.up.right").font(.caption).foregroundStyle(.secondary)
            }
            .padding(Spacing.control)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .background(Color.primary.opacity(0.045), in: RoundedRectangle(cornerRadius: Radius.medium))
        .help(item.status)
    }
}

package struct AgentPanelActions {
    let available: Bool
    let close: () -> Void
    let currentWork: () -> Void
    let sendNote: (() -> Void)?
    let open: (AgentWorkItem) -> Void
    package var computerAction: ((AgentComputerAction.Kind) -> Void)?

    package init(available: Bool, close: @escaping () -> Void, currentWork: @escaping () -> Void,
                 sendNote: (() -> Void)?, open: @escaping (AgentWorkItem) -> Void) {
        self.available = available
        self.close = close
        self.currentWork = currentWork
        self.sendNote = sendNote
        self.open = open
    }
}
