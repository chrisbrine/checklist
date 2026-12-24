import ChecklistOverview
import ChecklistTransport
import SwiftUI

struct AgentsView: View {
    let model: AgentsModel
    let watcher: WatchModel
    let openTicket: (WatchID) -> Void
    let openTriage: (WatchID) -> Void
    let openCurrentWork: (String, WatchID?) -> Void

    @Environment(\.scenePhase) private var phase
    @State private var project: String?
    @State private var preview: AgentMessageSelection?
    @State private var compose: AgentComposeSelection?
    @State private var computerAction: AgentComputerAction?

    private var projects: [WatchRow] {
        watcher.projects.value ?? []
    }

    private var coverage: AgentCoverage {
        let grants = Dictionary(projects.map { ($0.id.project.opaqueID, $0.value["grant_generation"].display ?? "") },
                                uniquingKeysWith: { first, _ in first })
        let names = Dictionary(projects.map { ($0.id.project.opaqueID, $0.title) }, uniquingKeysWith: { first, _ in first })
        return AgentCoverage(project: project, generation: project.opaqueID.flatMap { grants[$0] }.flatMap { $0.isEmpty ? nil : $0 },
                             visibleGrants: grants, projectNames: names)
    }

    private var ready: Bool { watcher.status == .current && watcher.projects.value != nil }
    private var visible: Bool { ready && model.coverage == coverage }
    private var selected: AgentRosterRowID? {
        model.selection.map { AgentRosterRowID($0.projectID, $0.session.id) }
    }

    private var messages: [AgentMessage] {
        (model.received.page?.rows ?? []).filter { coverage.visibleGrants[$0.id.projectID] != nil }
    }

    var body: some View {
        content
            .task(id: AgentConnectionContext(coverage: coverage, ready: ready)) { show() }
            .onChange(of: selected) { _, _ in clearSheets() }
            .onChange(of: visible) { _, visible in if !visible { clearSheets() } }
            .onChange(of: phase) { _, phase in if phase == .active && visible { model.refresh() } }
            .onDisappear { clearSheets(); model.hide() }
            .sheet(item: $compose, content: composer)
            .sheet(item: $preview, content: previewSheet)
            .sheet(item: $computerAction, content: machineActionSheet)
    }

    @ViewBuilder private var content: some View {
        if visible {
            roster
        } else if watcher.status == .stale || watcher.status == .waitingForReconciliation || watcher.status == .waitingForUnlock {
            ContentUnavailableView("Agents unavailable", systemImage: "wifi.slash",
                                   description: Text("Reconnect to refresh the agent roster."))
        } else {
            ProgressView("Loading Agents…").frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private var roster: some View {
        AgentRosterSurface(entries: model.roster.page?.rows ?? [], selected: selected,
                           actions: .init(dismiss: model.closeSession, open: model.open)) {
            VStack(alignment: .leading, spacing: Spacing.control) {
                HStack {
                    Text("Agents").checklistFont(.pageTitle).accessibilityAddTraits(.isHeader)
                    Spacer()
                    projectPicker
                    Button { model.refresh() } label: { Label("Refresh", systemImage: "arrow.clockwise") }
                        .labelStyle(.iconOnly).keyboardShortcut("r", modifiers: .command)
                        .disabled(model.loading)
                }
                HStack {
                    Toggle("Show quiet agents", isOn: Binding(get: { model.includeQuiet }, set: model.setIncludeQuiet))
                    Spacer()
                    AgentPageButtons(pages: model.roster, loading: model.loading, move: model.pageRoster)
                }
                rosterStatus
            }
        } panel: { focus in
            if let selection = model.selection { overview(selection, focus: focus) }
        }
    }

    @ViewBuilder private var rosterStatus: some View {
        if let issue = model.issue { Text(issue).checklistFont(.callout).foregroundStyle(.secondary) }
        if model.loading { ProgressView("Refreshing agents…").controlSize(.small) }
        else if model.roster.page?.rows.isEmpty == true {
            Text(model.includeQuiet ? "No current agents" : "No active agents")
                .checklistFont(.callout).foregroundStyle(.secondary)
        }
    }

    private var projectPicker: some View {
        Picker("Project", selection: Binding(get: { project.opaqueID }, set: { project = $0?.rawValue })) {
            Text("All Projects").tag(nil as OpaqueID?)
            ForEach(projects) { row in Text(row.title).tag(Optional(row.id.project.opaqueID)) }
        }
        .labelsHidden().fixedSize()
    }

    private func show() {
        guard ready, let client = watcher.client else { model.hide(); return }
        if let id = project.opaqueID, coverage.visibleGrants[id] == nil { project = nil }
        model.show(client, coverage: coverage)
    }

    private func overview(_ selection: AgentSelection, focus: FocusState<AgentRosterFocus?>.Binding) -> some View {
        let content = AgentPanelContent(session: model.session ?? selection.session, overview: model.overview,
                                        issue: model.overviewIssue, loading: model.overviewLoading)
        return AgentSessionPanel(content: content, actions: panelActions(selection), focus: focus) {
            received
        }
    }

    private func panelActions(_ selection: AgentSelection) -> AgentPanelActions {
        var actions = AgentPanelActions(available: model.overviewIssue == nil && !model.overviewLoading,
                                       close: model.closeSession, currentWork: { currentWork(selection) },
                                       sendNote: canCompose(in: selection.projectID) ? { prepareNote(selection, ticket: nil) } : nil,
                                       open: openWork)
        if actionsAvailable, let client = watcher.client, let computer = model.overview?.computer, computer.id != "unknown" {
            actions.computerAction = { kind in
                computerAction = .init(reads: AgentReads(client: client, windowID: UUID()), computer: computer,
                                       selection: selection, coverage: coverage, kind: kind)
            }
        }
        return actions
    }

    private var actionsAvailable: Bool { visible && model.overviewIssue == nil && !model.overviewLoading }

    @ViewBuilder private func machineActionSheet(_ target: AgentComputerAction) -> some View {
        if actionsAvailable, watcher.client === target.client {
            AgentComputerActionSheet(target: target) {
                model.closeSession()
                model.refresh()
            }
        } else {
            Button("Close") { computerAction = nil }.keyboardShortcut(.cancelAction).padding()
        }
    }

    private func openWork(_ work: AgentWorkItem) {
        switch work.kind {
        case .ticket: openTicket(work.id)
        case .triage: openTriage(work.id)
        }
    }

    private func currentWork(_ selection: AgentSelection) {
        guard let project = projects.first(where: { $0.id.project.opaqueID == selection.projectID.opaqueID }) else { return }
        openCurrentWork(selection.session.id, project.id)
    }

    private func prepareNote(_ selection: AgentSelection, ticket: WatchID?) {
        guard let session = model.session, canCompose(in: selection.projectID) else { return }
        compose = .init(row: .init(selection.projectID, session.id), session: session, ticket: ticket, project: selection.projectID)
    }

    private func canCompose(in project: String) -> Bool {
        projects.contains { $0.id.project.opaqueID == project.opaqueID && $0.value["archived"].bool != true }
    }

    @ViewBuilder private func composer(_ form: AgentComposeSelection) -> some View {
        if visible, selected == form.row, let client = watcher.client {
            AgentNoteView(client: client, recipient: form.session, projects: projects.filter { $0.value["archived"].bool != true },
                          prefill: form.ticket,
                          initialProject: form.project, groups: AgentMessageGroup.group(messages), didSend: model.refresh)
        } else {
            Button("Close") { compose = nil }.keyboardShortcut(.cancelAction).padding()
        }
    }

    @ViewBuilder private func previewSheet(_ item: AgentMessageSelection) -> some View {
        if canPreview(item), let message = messages.first(where: { $0.id == item.message }) {
            AgentMessagePreview(message: message, load: {
                let text = try await model.messageText(item.message, session: item.row.session.rawValue, coverage: item.coverage)
                guard canPreview(item) else { throw CancellationError() }
                return text
            }, close: { preview = nil })
        } else {
            Button("Close") { preview = nil }.keyboardShortcut(.cancelAction).padding()
        }
    }

    private func canPreview(_ item: AgentMessageSelection) -> Bool {
        visible && preview == item && selected == item.row && coverage == item.coverage &&
            messages.contains { $0.id == item.message }
    }

    private func clearSheets() {
        compose = nil
        preview = nil
        computerAction = nil
    }
}

private extension AgentsView {
    var received: some View {
        let grouped = AgentMessageGroup.group(messages)
        return VStack(alignment: .leading, spacing: Spacing.group) {
            Text("Received").checklistFont(.sectionTitle).accessibilityAddTraits(.isHeader)
            if let selection = model.selection {
                if model.received.page != nil && grouped.isEmpty { Text("No received notes").foregroundStyle(.secondary) }
                ForEach(projects) { project in
                    let scoped = grouped.filter { $0.id.projectID == project.id.project.opaqueID }
                    if !scoped.isEmpty { projectNotes(project, groups: scoped, selection: selection) }
                }
                AgentPageButtons(pages: model.received, loading: model.overviewLoading, move: model.pageReceived)
            }
        }
    }

    func projectNotes(_ project: WatchRow, groups: [AgentMessageGroup], selection: AgentSelection) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text(project.title).checklistFont(.bodyStrong)
            ForEach(groups) { group in receivedGroup(group, selection: selection) }
        }
    }

    @ViewBuilder func receivedGroup(_ group: AgentMessageGroup, selection: AgentSelection) -> some View {
        if group.history {
            DisclosureGroup("History · " + group.title) { contents(group, selection: selection) }
        } else {
            Text(group.title).checklistFont(.bodyStrong)
            contents(group, selection: selection)
        }
    }

    func contents(_ group: AgentMessageGroup, selection: AgentSelection) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            HStack {
                if let ticket = group.id.ticket { Button("Open ticket") { openTicket(ticket) } }
                if group.writable && canCompose(in: selection.projectID) {
                    Button("Send note") { prepareNote(selection, ticket: group.id.ticket) }.disabled(model.overviewLoading)
                }
            }
            ForEach(group.messages) { message in
                note(message, selection: selection)
            }
        }
    }

    func note(_ message: AgentMessage, selection: AgentSelection) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            HStack {
                Text([message.sender, label(message.origin), label(message.kind)].joined(separator: " · "))
                AgentTimestamp(value: message.time)
            }
            .checklistFont(.caption).foregroundStyle(.secondary)
            Button {
                preview = .init(message: message.id, row: .init(selection.projectID, selection.session.id), coverage: coverage)
            } label: {
                Text(verbatim: message.preview).lineLimit(3).frame(maxWidth: .infinity, alignment: .leading)
            }
            .buttonStyle(.borderless)
            AgentDeliveryStatus(message.evidence)
        }
    }
}

private struct AgentConnectionContext: Hashable {
    let coverage: AgentCoverage
    let ready: Bool
}

private struct AgentComposeSelection: Identifiable {
    let id = UUID()
    let row: AgentRosterRowID
    let session: AgentSession
    let ticket: WatchID?
    let project: String
}

private struct AgentMessageSelection: Identifiable, Equatable {
    let id = UUID()
    let message: AgentMessage.ID
    let row: AgentRosterRowID
    let coverage: AgentCoverage
}
