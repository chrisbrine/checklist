import ChecklistTransport
import SwiftUI

struct AgentsSection: ViewModifier {
    let watcher: WatchModel
    let agents: AgentsModel

    @State private var showAgents = false
    @Environment(\.scenePhase) private var phase

    func body(content: Content) -> some View {
        Group {
            if showAgents {
                AgentsView(model: agents, watcher: watcher, openTicket: { ticket in
                    showAgents = false
                    watcher.open(.ticket(ticket))
                }, openCurrentWork: { session, project in
                    watcher.selectProject(project, actualAssignee: session)
                    showAgents = false
                })
            } else {
                content
            }
        }
        .toolbar {
            ToolbarItem {
                Button(showAgents ? "Tickets" : "Agents", systemImage: showAgents ? "tray.full" : "person.2") {
                    showAgents.toggle()
                }
            }
        }
        .onChange(of: watcher.status) { _, status in
            if status == .revoked || status == .authenticationRequired { showAgents = false }
        }
        .onChange(of: phase) { _, phase in
            if showAgents && phase == .active && watcher.status == .current { agents.refresh() }
        }
        .onDisappear { agents.hide() }
    }
}

private struct AgentsView: View {
    let model: AgentsModel
    let watcher: WatchModel
    let openTicket: (WatchID) -> Void
    let openCurrentWork: (String, WatchID?) -> Void

    @State private var project: String?
    @State private var preview: Preview?
    @State private var compose: Compose?

    private struct Compose: Identifiable {
        let id = UUID()
        let session: AgentSession
        let ticket: WatchID?
        let project: String?
    }

    private struct Preview: Identifiable, Equatable {
        let id = UUID()
        let message: AgentMessage.ID
        let session: String
        let coverage: AgentCoverage
    }

    private var projects: [WatchRow] {
        (watcher.projects.value ?? []).filter { $0.value["archived"].bool != true }
    }

    private var coverage: AgentCoverage {
        let grants = Dictionary(projects.map { ($0.id.project.opaqueID, $0.value["grant_generation"].display ?? "") },
                                uniquingKeysWith: { first, _ in first })
        return AgentCoverage(project: project, generation: project.opaqueID.flatMap { grants[$0] }.flatMap { $0.isEmpty ? nil : $0 },
                             visibleGrants: grants)
    }

    private var projectIDs: Set<OpaqueID> { Set(projects.map(\.id.project.opaqueID)) }

    private var groups: [AgentMessageGroup] { AgentMessageGroup.group(messages) }

    private var messages: [AgentMessage] {
        (model.received.page?.rows ?? []).filter { projectIDs.contains($0.id.projectID) }
    }

    private var ready: Bool { watcher.status == .current && watcher.projects.value != nil }

    private var visible: Bool { ready && model.coverage == coverage }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("Agents").font(.title2.bold()).accessibilityAddTraits(.isHeader)
                Spacer()
                Picker("Project", selection: Binding(get: { project.opaqueID }, set: { project = $0?.rawValue })) {
                    Text("All Projects").tag(nil as OpaqueID?)
                    ForEach(projects) { row in Text(row.title).tag(Optional(row.id.project.opaqueID)) }
                }
                .fixedSize()
                Button("Refresh", systemImage: "arrow.clockwise") { model.refresh() }
                    .keyboardShortcut("r", modifiers: .command)
                    .disabled(!visible || model.loading)
            }
            .padding(14)
            Divider()
            agentContent
        }
        .task(id: ConnectionContext(coverage: coverage, ready: ready)) {
            if ready, let client = watcher.client, project.opaqueID.map({ projectIDs.contains($0) }) != false {
                model.show(client, coverage: coverage)
            }
        }
        .onChange(of: ready) { _, ready in
            if !ready {
                preview = nil
                compose = nil
            }
        }
        .onChange(of: coverage) { _, _ in preview = nil }
        .onChange(of: preview.map(canPreview)) { _, allowed in
            if allowed == false { preview = nil }
        }
        .onChange(of: projectIDs) { _, projects in
            if let project = project.opaqueID, !projects.contains(project) { self.project = nil }
            if let compose, compose.project.opaqueID.map({ !projects.contains($0) }) == true { self.compose = nil }
        }
        .onChange(of: model.session?.identity) { _, session in
            if compose?.session.identity != session { compose = nil }
            preview = nil
        }
        .onDisappear { conceal() }
        .sheet(item: $compose) { form in
            if visible, let client = watcher.client, model.session?.identity == form.session.identity {
                AgentNoteView(client: client, recipient: form.session, projects: projects, prefill: form.ticket,
                              initialProject: form.project, groups: groups, didSend: model.refresh)
            }
        }
        .sheet(item: $preview) { selection in
            previewSheet(selection)
        }
    }

    @ViewBuilder
    private func previewSheet(_ selection: Preview) -> some View {
        if canPreview(selection), let message = messages.first(where: { $0.id == selection.message }) {
            AgentMessagePreview(message: message, load: {
                let text = try await model.messageText(selection.message, session: selection.session,
                                                       coverage: selection.coverage)
                guard canPreview(selection) else { throw CancellationError() }
                return text
            }, close: { preview = nil })
        } else {
            Button("Close") { preview = nil }.keyboardShortcut(.cancelAction).padding()
        }
    }

    @ViewBuilder
    private var agentContent: some View {
        if visible {
            HSplitView {
                roster.frame(minWidth: 205, idealWidth: 245, maxWidth: 310)
                received
            }
        } else if watcher.status == .stale || watcher.status == .waitingForReconciliation {
            ContentUnavailableView("Agents unavailable", systemImage: "wifi.slash",
                                   description: Text("Reconnect to refresh the roster and Received."))
        } else {
            ProgressView("Loading Agents…").frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private var sessionRows: some View {
        ForEach(model.sessions.page?.rows ?? [], id: \.identity) { session in
            VStack(alignment: .leading, spacing: 4) {
                Button(session.label) { model.setSession(session) }
                    .buttonStyle(.borderless)
                    .fontWeight(model.session?.identity == session.identity ? .semibold : .regular)
                    .accessibilityAddTraits(model.session?.identity == session.identity ? .isSelected : [])
                Text([session.provider, label(session.state), label(session.observation)].joined(separator: " · "))
                    .font(.caption).foregroundStyle(.secondary)
                if let time = session.lastObserved {
                    Text("Last observed \(time)").font(.caption).foregroundStyle(.secondary)
                }
            }
        }
    }

    private var computerRows: some View {
        ForEach(model.computers.page?.rows ?? [], id: \.identity) { computer in
            VStack(alignment: .leading, spacing: 4) {
                Button {
                    model.setMachine(model.machine.opaqueID == computer.identity ? nil : computer.id)
                } label: {
                    Label(computer.label, systemImage: model.machine.opaqueID == computer.identity ? "chevron.down" : "chevron.right")
                }
                .buttonStyle(.borderless)
                if let time = computer.lastVerifiedContact {
                    Text("Last verified contact \(time)").font(.caption).foregroundStyle(.secondary)
                }
            }
        }
    }

    private func receivedGroups(_ session: AgentSession) -> some View {
        ForEach(projects.filter { row in groups.contains { $0.id.projectID == row.id.project.opaqueID } }) { row in
            VStack(alignment: .leading, spacing: 12) {
                Text(row.title).font(.headline)
                ForEach(groups.filter { $0.id.projectID == row.id.project.opaqueID }) { group in
                    receivedGroup(group, session: session)
                }
            }
        }
    }

    @ViewBuilder
    private func receivedGroup(_ group: AgentMessageGroup, session: AgentSession) -> some View {
        if group.history {
            DisclosureGroup("History · " + group.title) { contents(group, session: session) }
        } else {
            VStack(alignment: .leading, spacing: 8) {
                Text(group.title).font(.subheadline.weight(.semibold))
                contents(group, session: session)
            }
        }
    }

    private func canPreview(_ selection: Preview) -> Bool {
        visible && preview == selection && model.session?.identity == selection.session.opaqueID && coverage == selection.coverage &&
            messages.contains { $0.id == selection.message }
    }

    private struct ConnectionContext: Hashable {
        let coverage: AgentCoverage
        let ready: Bool
    }

    private func conceal() {
        model.hide()
        compose = nil
        preview = nil
    }

    private var roster: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                Text("Computers").font(.headline)
                if model.computers.page?.rows.isEmpty == true { Text("No computers").foregroundStyle(.secondary) }
                computerRows
                paging(model.computers, move: model.pageComputers)
                if model.machine != nil {
                    Divider()
                    Toggle("Include ended sessions", isOn: Binding(get: { model.includeEnded }, set: model.setIncludeEnded))
                    if model.sessions.page?.rows.isEmpty == true { Text("No sessions").foregroundStyle(.secondary) }
                    sessionRows
                    paging(model.sessions, move: model.pageSessions)
                }
                if model.loading { ProgressView().controlSize(.small) }
                if let issue = model.issue { Text(issue).foregroundStyle(.secondary) }
            }
            .padding(14)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private var received: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if let session = model.session {
                    receivedHeader(session)
                    if model.received.page != nil && groups.isEmpty { Text("No received messages").foregroundStyle(.secondary) }
                    receivedGroups(session)
                    paging(model.received, move: model.pageReceived)
                } else {
                    Text("Select a session to see what it received.").foregroundStyle(.secondary)
                }
            }
            .padding(16)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func receivedHeader(_ session: AgentSession) -> some View {
        HStack {
            Text("Received · \(session.label)").font(.headline)
            Spacer()
            Button("Current work") {
                let selectedProject = projects.first { $0.id.project.opaqueID == project.opaqueID }?.id
                guard project == nil || selectedProject != nil else { return }
                openCurrentWork(session.id, selectedProject)
            }
            Button("Send note") { compose = Compose(session: session, ticket: nil, project: project) }
                .disabled(projects.isEmpty || model.loading)
        }
    }

    private func contents(_ group: AgentMessageGroup, session: AgentSession) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                if let ticket = group.id.ticket { Button("Open ticket") { openTicket(ticket) } }
                if group.writable {
                    Button("Send note") {
                        compose = Compose(session: session, ticket: group.id.ticket, project: group.id.projectID.rawValue)
                    }
                    .disabled(model.loading)
                }
            }
            ForEach(group.messages) { message in
                VStack(alignment: .leading, spacing: 3) {
                    Text([message.sender, label(message.origin), label(message.kind), message.time].joined(separator: " · "))
                        .font(.caption).foregroundStyle(.secondary)
                    Button { preview = Preview(message: message.id, session: session.id, coverage: coverage) } label: {
                        Text(verbatim: message.preview).lineLimit(3).frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .buttonStyle(.borderless)
                    Text(message.evidence.display)
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
        }
    }

    private func paging<Row>(_ pages: AgentPaging<Row>, move: @escaping (AgentPageMove) -> Void) -> some View {
        HStack {
            if !pages.back.isEmpty { Button("Previous") { move(.previous) } }
            if pages.page?.next != nil { Button("Next") { move(.next) } }
        }
        .disabled(model.loading)
    }
}

private struct AgentMessagePreview: View {
    let message: AgentMessage
    let load: () async throws -> String
    let close: () -> Void
    @State private var bodyText: WatchLoad<String> = .loading

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Message").font(.title2)
            switch bodyText {
            case .loading:
                text(message.preview)
                ProgressView("Loading full message…").controlSize(.small)
            case .loaded(let body):
                text(body)
            case .failed(.denied):
                Text("Access to this message was denied.")
            case .failed(.missing):
                Text("This message is no longer available.")
            case .failed:
                text(message.preview)
                if message.truncated { Text("Full message unavailable. Showing the preview.").foregroundStyle(.secondary) }
            }
            Button("Close", action: close).keyboardShortcut(.cancelAction)
        }
        .padding().frame(minWidth: 450, minHeight: 260)
        .task {
            do {
                bodyText = .loaded(try await load())
            } catch is CancellationError {
                if !Task.isCancelled { bodyText = .failed(.stale) }
            } catch {
                if !Task.isCancelled { bodyText = .failed(WatchIssue(error)) }
            }
        }
    }

    private func text(_ body: String) -> some View {
        ScrollView { Text(verbatim: body).frame(maxWidth: .infinity, alignment: .leading) }
            .textSelection(.enabled)
    }
}
