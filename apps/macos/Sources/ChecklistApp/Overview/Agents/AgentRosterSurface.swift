import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct AgentRosterRowID: Hashable, Sendable {
    package let project: OpaqueID
    package let session: OpaqueID

    package init(_ project: String, _ session: String) {
        self.project = project.opaqueID
        self.session = session.opaqueID
    }

    var accessibilityID: String { "Agent.row.\(project.rawValue).\(session.rawValue)" }
}

package enum AgentRosterFocus: Hashable {
    case row(AgentRosterRowID), close, roster
}

package struct AgentRosterActions {
    let dismiss: () -> Void
    let open: (AgentRosterAgent, String) -> Void

    package init(dismiss: @escaping () -> Void, open: @escaping (AgentRosterAgent, String) -> Void) {
        self.dismiss = dismiss
        self.open = open
    }
}

package struct AgentRosterSurface<Header: View, Panel: View>: View {
    let entries: [AgentRosterEntry]
    let selected: AgentRosterRowID?
    let actions: AgentRosterActions
    @ViewBuilder let header: () -> Header
    @ViewBuilder let panel: (FocusState<AgentRosterFocus?>.Binding) -> Panel

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @FocusState private var focus: AgentRosterFocus?
    @State private var openingRow: AgentRosterRowID?

    package init(
        entries: [AgentRosterEntry], selected: AgentRosterRowID?, actions: AgentRosterActions,
        @ViewBuilder header: @escaping () -> Header,
        @ViewBuilder panel: @escaping (FocusState<AgentRosterFocus?>.Binding) -> Panel
    ) {
        self.entries = entries
        self.selected = selected
        self.actions = actions
        self.header = header
        self.panel = panel
    }

    package var body: some View {
        GeometryReader { proxy in
            ZStack(alignment: .trailing) {
                roster
                    .accessibilityHidden(selected != nil)
                if selected != nil { overlay(in: proxy.size.width) }
            }
        }
        .animation(reduceMotion ? nil : .easeInOut(duration: 0.22), value: selected)
        .task(id: selected) {
            await Task.yield()
            if !Task.isCancelled { updateFocus() }
        }
    }

    private var roster: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.control) {
                header()
                    .focusable()
                    .focused($focus, equals: .roster)
                ForEach(entries) { entry in
                    agentRow(entry)
                }
            }
            .padding(Spacing.page)
            .frame(maxWidth: 900)
            .frame(maxWidth: .infinity)
        }
        .accessibilityIdentifier("Agent.roster")
    }

    private func agentRow(_ entry: AgentRosterEntry) -> some View {
        let id = entry.id
        return Button {
            openingRow = id
            actions.open(entry.agent, entry.project.id)
        } label: {
            AgentRosterRow(entry: entry, selected: id == selected)
        }
        .buttonStyle(.plain)
        .focusable()
        .focused($focus, equals: .row(id))
        .accessibilityAddTraits(id == selected ? .isSelected : [])
        .accessibilityValue(entry.agent.active ? "Active" : "Quiet")
        .accessibilityIdentifier(id.accessibilityID)
    }

    @ViewBuilder private func overlay(in width: CGFloat) -> some View {
        Button(action: actions.dismiss) {
            Rectangle().fill(.black.opacity(0.14)).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusable(false)
        .accessibilityLabel("Dismiss session overview")
        .accessibilityIdentifier("Agent.dismissOverview")
        .transition(.opacity)

        panel($focus)
            .frame(width: min(435, max(210, width - 56)))
            .frame(maxHeight: .infinity)
            .background(.background)
            .overlay(alignment: .leading) { Rectangle().fill(.separator).frame(width: 1) }
            .shadow(color: .black.opacity(0.14), radius: 10, x: -3)
            .transition(reduceMotion ? .opacity : .move(edge: .trailing))
    }

    private func updateFocus() {
        if let selected {
            openingRow = selected
            focus = .close
        } else if let openingRow {
            restoreFocus(openingRow)
            self.openingRow = nil
        }
    }

    private func restoreFocus(_ id: AgentRosterRowID) {
        focus = entries.contains { $0.id == id } ? .row(id) : .roster
    }
}

struct AgentRosterRow: View {
    let entry: AgentRosterEntry
    let selected: Bool
    private var agent: AgentRosterAgent { entry.agent }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            HStack(alignment: .top, spacing: Spacing.control) {
                AgentStateDot(active: agent.active).padding(.top, Spacing.small)
                identity
                Spacer(minLength: Spacing.small)
                AgentTimestamp(value: agent.session.lastSeen, prefix: "Last seen")
                    .foregroundStyle(.secondary).checklistFont(.caption)
                Image(systemName: "chevron.right").foregroundStyle(.tertiary).font(.caption)
            }
            ForEach(Array(agent.work.enumerated()), id: \.offset) { _, work in
                AgentWorkLabel(work: work).padding(.leading, 19)
            }
        }
        .padding(Spacing.control)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background {
            RoundedRectangle(cornerRadius: Radius.medium)
                .fill(selected ? Color.accentColor.opacity(0.16) : Color.primary.opacity(0.035))
        }
        .contentShape(Rectangle())
    }

    private var identity: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(agent.session.label).checklistFont(.bodyStrong).lineLimit(1)
            Text(verbatim: "\(agent.session.providerAndModel) · \(entry.computer.label) · \(entry.project.name)")
                .checklistFont(.caption).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
                .help(Text(verbatim: entry.computer.nameHelp ?? ""))
        }
    }
}

struct AgentStateDot: View {
    let active: Bool

    var body: some View {
        Circle().fill(active ? Color.green : Color.secondary)
            .frame(width: 7, height: 7)
            .accessibilityLabel(active ? "Active" : "Quiet")
    }
}

extension AgentSession {
    var providerAndModel: String {
        let name = switch provider.lowercased() {
        case "codex": "Codex"
        case "claude": "Claude"
        case "gemini": "Gemini"
        default: provider.capitalized
        }
        return [name, model].compactMap { $0 }.joined(separator: " · ")
    }
}

struct AgentWorkLabel: View {
    let work: AgentWorkItem

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(work.title == work.key ? work.key : "\(work.key) · \(work.title)")
                .lineLimit(2)
            HStack(spacing: Spacing.tight) {
                if let roles = work.roleSummary { Text(roles).help(work.statedRole?.note ?? "") }
                AgentTimestamp(value: work.since)
            }
            .foregroundStyle(.secondary)
        }
        .checklistFont(.caption)
    }
}
