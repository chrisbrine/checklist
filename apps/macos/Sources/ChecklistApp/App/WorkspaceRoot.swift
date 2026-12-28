import ChecklistMedia
import ChecklistOverview
import ChecklistStyle
import ChecklistTransport
import SwiftUI
#if canImport(ChecklistPreferences)
import ChecklistPreferences
#endif
#if canImport(ChecklistProjectSettings)
import ChecklistProjectSettings
#endif

enum WorkspaceSheet: Hashable, Identifiable {
    case capture, settings, newProject
    case projectSettings(WatchID)
    case projectWorkSettings(WatchID)

    var id: Self { self }
}

struct WorkspaceRoutes: Equatable {
    weak var state: WorkspaceWindowState?
    weak var runtime: ChecklistRuntime?

    static func == (lhs: Self, rhs: Self) -> Bool { lhs.state === rhs.state && lhs.runtime === rhs.runtime }

    @MainActor func open(_ sheet: WorkspaceSheet) { state?.sheet = sheet }
    @MainActor func open(_ link: StorageLink) { runtime?.open(link) }
    @MainActor func reconnect() { runtime?.reconnect() }
    @MainActor func openInbox(project: String, kind: String, id: String) { state?.openInbox(project: project, kind: kind, id: id) }
}

extension EnvironmentValues {
    @Entry var workspaceRoutes = WorkspaceRoutes()
}

struct WorkspaceRoot: View {
    let runtime: ChecklistRuntime
    @Bindable var state: WorkspaceWindowState
    @State private var settingsStorageReader = UUID()
    @State private var settingsMediaID = UUID()
    @State private var captureEditor = CaptureLifecycle()

    var body: some View {
        Group {
            if state.watcher.available { connectedWorkspace }
            else if runtime.connection.startupPending { ProgressView("Connecting…") }
            else { ConnectionView(connection: runtime.connection) }
        }
        .frame(minWidth: 600, minHeight: 440)
        .sheet(item: $state.sheet, content: sheet)
        .environment(\.administrationPresenter, state.adminPresenter(runtime))
        .modifier(WorkspaceProjectIcons(watcher: state.watcher, cache: runtime.projectIcons))
    }

    private var connectedWorkspace: some View {
        VStack(spacing: Spacing.none) {
            WorkspaceAdmissionBar(watcher: state.watcher)
            WorkspacePendingBar(connection: runtime.connection, check: runtime.checkPendingChanges)
            RevocationStatusBar(watcher: state.watcher)
            ChecklistWorkspace(watcher: state.watcher, inbox: state.inbox, globalInboxCount: runtime.windows.primary.inbox.count,
                               agents: state.agents,
                               connectionLabel: runtime.connection.status, destination: $state.destination,
                               mediaProject: $state.mediaProject,
                               actions: .init(capture: { state.sheet = .capture },
                                              newProject: { state.sheet = .newProject }, projectSettings: openProjectSettings,
                                              openStorage: runtime.open))
        }
        .environment(\.mediaReviewLink, state.mediaLink)
        .environment(\.ownerNoteLink, state.noteLink)
        .environment(\.ownerNoteDeliveryChanged, .init(send: runtime.refreshNoteDeliveries))
        .environment(\.workspaceRoutes, .init(state: state, runtime: runtime))
    }

    @ViewBuilder
    private func sheet(_ sheet: WorkspaceSheet) -> some View {
        let client = runtime.connection.settingsClient
        switch sheet {
        case .capture:
            captureSheet
        case .settings:
            WorkspaceSettings(runtime: runtime, modal: true).frame(width: 740, height: 640)
        case .newProject:
            NewProjectSheet(client: client, created: projectCreated)
        case .projectSettings(let id):
            projectSettings(id, client: client)
        case .projectWorkSettings(let id):
            projectSettings(id, client: client, tab: .work)
        }
    }

    private var captureSheet: some View {
        WorkspaceCapture(
            watcher: state.watcher,
            presentation: .init(initialProject: state.watcher.selectedProject?.project,
                                draftID: state.captureDraftKey, lifecycle: captureEditor),
            open: state.openTicket, close: { state.sheet = nil }
        )
        .onAppear { runtime.quick.addEditor(captureEditor) }
    }

    private func openProjectSettings() {
        if let project = state.watcher.selectedProject { state.sheet = .projectSettings(project) }
    }

    private func projectCreated(_ id: String) {
        state.destination = .tickets
        state.mediaProject = nil
        state.watcher.selectProject(.init(id, id))
        state.watcher.refresh()
    }

    @ViewBuilder private func projectSettings(_ id: WatchID, client: ChecklistClient?, tab: ProjectSettingsTab = .identity) -> some View {
        if let project = state.watcher.projects.value?.first(where: { $0.id == id }) {
            ProjectSettingsSheet(project: project.value, client: client, refresh: state.watcher.refresh, initialTab: tab) {
                if let client { projectStorage(project, client: client) }
            }
            .environment(\.projectSettingsNavigation, navigateSettings)
            .environment(\.projectMediaSettings, projectMediaSettings(client))
        } else {
            ContentUnavailableView("Project unavailable", systemImage: "folder.badge.questionmark")
        }
    }

    private func navigateSettings(_ destination: ProjectSettingsDestination, _ project: String) {
        state.destination = .tickets
        state.mediaProject = nil
        state.watcher.selectProject(.init(project, project))
        state.watcher.selectTab(destination == .epics ? .epics : .tickets)
        state.sheet = nil
    }

    private func projectMediaSettings(_ client: ChecklistClient?) -> ProjectMediaSettingsContent? {
        guard let client else { return nil }
        return .init(client: client, viewID: settingsMediaID) { project in
            guard let id = project["id"].string else { return AnyView(EmptyView()) }
            return AnyView(MediaProjectSettings(project: id, client: client, writable: project["archived"].bool != true,
                                                openTicket: openMediaTicket, changed: state.watcher.refresh)
                .id(id).id(ObjectIdentifier(client)))
        }
    }

    private func openMediaTicket(_ ticket: WatchID) {
        state.sheet = nil
        state.openTicket(ticket)
    }

    private func projectStorage(_ row: WatchRow, client: ChecklistClient) -> some View {
        ProjectStorageSettingsView(client: StorageClient(client, namespace: settingsStorageReader), project: .init(id: row.id.project, name: row.title),
                                   open: runtime.open)
    }
}

struct WorkspacePendingBar: View {
    let connection: ConnectionModel
    let check: () -> Void

    var body: some View {
        VStack(spacing: Spacing.none) {
            if connection.pendingCount > 0 { pendingRow }
            if let notice = connection.pendingNotice { noticeRow(notice) }
        }
    }

    private var pendingRow: some View {
        bar(Label("Awaiting \(connection.pendingCount) command receipts", systemImage: "clock")) {
            Button("Check status", action: check).disabled(connection.settingsClient == nil)
        }
    }

    private func noticeRow(_ notice: String) -> some View {
        bar(Label(notice, systemImage: "info.circle")) { Button("Dismiss") { connection.pendingNotice = nil } }
    }

    private func bar<Action: View>(_ label: Label<Text, Image>, @ViewBuilder action: () -> Action) -> some View {
        HStack { label; Spacer(); action() }.checklistFont(.caption).padding(Spacing.control).background(.bar)
    }
}
