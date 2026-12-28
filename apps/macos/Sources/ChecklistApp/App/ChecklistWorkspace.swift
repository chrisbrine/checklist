import ChecklistTransport
import SwiftUI
#if canImport(ChecklistProjectSettings)
import ChecklistProjectSettings
#endif
#if canImport(ChecklistMedia)
import ChecklistMedia
#endif

enum WorkspaceDestination: String, Codable, Equatable {
    case overview, tickets, needsYou, agents, activity
}

struct WorkspaceActions {
    let capture: () -> Void
    let newProject: () -> Void
    let projectSettings: () -> Void
    let openStorage: (StorageLink) -> Void
}

struct ChecklistWorkspace: View {
    let watcher: WatchModel
    let inbox: OwnerInboxModel
    let globalInboxCount: Int?
    let agents: AgentsModel
    let connectionLabel: String
    @Binding var destination: WorkspaceDestination
    @Binding var mediaProject: OpaqueID?
    @Environment(\.workspaceRoutes) private var routes
    let actions: WorkspaceActions
    @AppStorage("sidebarVisible") private var sidebarVisible = true
    @AppStorage("sidebarWidth") private var sidebarWidth = 224.0
    @GestureState private var sidebarDrag: CGFloat = 0
    @State private var agentSheet: WorkspaceAgentSheet?

    var body: some View {
        HStack(spacing: Spacing.none) {
            if sidebarVisible {
                WorkspaceSidebar(watcher: watcher, destination: destination, inboxCount: globalInboxCount,
                                 connectionLabel: connectionLabel, select: select)
                    .frame(width: boundedSidebarWidth(sidebarWidth + sidebarDrag))
                sidebarResizeHandle
            }
            mainPane.frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .checklistWorkspacePreferences()
        .tint(.checklistAccentText)
        .toolbar {
            ToolbarItem(placement: .navigation) {
                Button("Toggle sidebar", systemImage: "sidebar.left") { sidebarVisible.toggle() }
                    .keyboardShortcut("s", modifiers: [.command, .control])
                    .help("Toggle sidebar (⌃⌘S)")
            }
            ToolbarItem(placement: .navigation) { projectSwitcher }
            ToolbarItem { Button("New Ticket", systemImage: "square.and.pencil", action: actions.capture) }
            ToolbarItem { if showsGroupCreation { createGroup } }
        }
        .modifier(WorkspaceInboxReads(watcher: watcher, inbox: inbox, visit: routes.state?.needsYou, open: destination == .needsYou))
    }

    private var createGroup: some View {
        CreateGroupButton(kind: watcher.tab == .epics ? .epic : .triage, projects: watcher.projects.value ?? [],
                          initialProject: watcher.selectedProject, client: watcher.status == .current ? watcher.client : nil,
                          onCreated: openCreatedGroup)
    }

    private var showsGroupCreation: Bool {
        destination == .tickets && watcher.navigation.current == nil &&
            (mediaProject == nil || mediaProject != watcher.selectedProject?.project.opaqueID)
    }

    private func openCreatedGroup(_ id: WatchID) {
        let destination: WatchDestination = watcher.tab == .epics ? .epic(id) : .triage(id)
        open(destination)
    }

    private var projectSwitcher: some View {
        ProjectPickerButton(projects: (watcher.projects.value ?? []).map(\.value), currentID: watcher.selectedProject?.project,
                            select: selectProject, create: actions.newProject, settings: actions.projectSettings)
    }

    private func selectProject(_ id: String?) {
        select(.tickets, project: id.map { WatchID($0, $0) })
    }

    private var sidebarResizeHandle: some View {
        Rectangle().fill(.clear).frame(width: 6).contentShape(Rectangle())
            .overlay { Rectangle().fill(.separator).frame(width: 1) }
            .gesture(DragGesture(minimumDistance: 2, coordinateSpace: .global)
                .updating($sidebarDrag) { drag, width, _ in width = drag.translation.width }
                .onEnded { adjustSidebar($0.translation.width) })
            .focusable()
            .onKeyPress(.leftArrow) { adjustSidebar(-10); return .handled }
            .onKeyPress(.rightArrow) { adjustSidebar(10); return .handled }
            .help("Drag to resize sidebar, or use Left and Right Arrow")
            .accessibilityElement()
            .accessibilityLabel("Sidebar width")
            .accessibilityValue("\(Int(boundedSidebarWidth(sidebarWidth + sidebarDrag))) points")
            .accessibilityAdjustableAction { direction in
                switch direction {
                case .increment: adjustSidebar(10)
                case .decrement: adjustSidebar(-10)
                @unknown default: break
                }
            }
    }

    private func adjustSidebar(_ change: CGFloat) {
        sidebarWidth = boundedSidebarWidth(sidebarWidth + change)
    }

    private func boundedSidebarWidth(_ width: CGFloat) -> CGFloat {
        width.isFinite ? min(340, max(180, width)) : 224
    }

    @ViewBuilder
    private var mainPane: some View {
        switch destination {
        case .overview:
            workspacePlace(WorkspacePageRegistry.overviewName, title: "Overview",
                           preference: routes.state?.workspacePages.overview, hasSearch: true) {
                OverviewView(watcher: watcher, openTicket: openTicket, openProject: { select(.tickets, project: $0) },
                             openNeedsYou: openNeedsYou)
            }
        case .tickets:
            VStack(spacing: Spacing.none) {
                archivedProjectBanner
                ProjectWorkspace(watcher: watcher, connectionLabel: connectionLabel,
                                 mediaProject: $mediaProject, openTicket: openTicket)
            }
        case .activity:
            workspacePlace(WorkspacePageRegistry.activityName, title: "Activity",
                           preference: routes.state?.workspacePages.activity, hasSearch: true) {
                ActivityView(watcher: watcher, project: watcher.selectedProject)
            }
        case .agents:
            workspacePlace(WorkspacePageRegistry.agentsName, title: "Agents",
                           preference: routes.state?.workspacePages.agents) {
                AgentsView(model: agents, watcher: watcher, openTicket: openTicket,
                           openTriage: { open(.triage($0)) }, openCurrentWork: { session, project in
                    watcher.selectProject(project, actualAssignee: session)
                    mediaProject = nil
                    destination = .tickets
                })
            }
            .sheet(item: $agentSheet) { target in
                SharedAgentSheet(target: target, refresh: watcher.refresh)
            }
        case .needsYou:
            if watcher.status == .current, let client = watcher.client, let visit = routes.state?.needsYou {
                NeedsYouPlace(watcher: watcher, inbox: inbox, host: (client, visit, routes.runtime?.connection.desktopEvents),
                              openStorage: actions.openStorage,
                              links: (openTicket, { open(.project(WatchID($0, $0))) }))
            } else {
                ContentUnavailableView("Needs You unavailable", systemImage: ChecklistSymbol.needsYou,
                                       description: Text(connectionLabel))
            }
        }
    }

    @ViewBuilder
    private func workspacePlace<Native: View>(
        _ name: String,
        title: String,
        preference: PagePreference?,
        hasSearch: Bool = false,
        @ViewBuilder native: @escaping () -> Native
    ) -> some View {
        if let preference {
            let projects = WorkspacePageRegistry.projects(for: name, rows: watcher.projects.value ?? [])
            let bridge = workspaceBridge()
            WorkspacePagePlace(
                WorkspacePageSpec(pageName: name, switchTitle: title, preference: preference, hasSearch: hasSearch),
                projects: projects,
                host: (watcher.status == .current ? watcher.client : nil, routes.runtime?.connection.desktopEvents),
                registry: { offers in
                    bridge.offers = offers
                    return switch name {
                    case WorkspacePageRegistry.agentsName: WorkspacePageRegistry.agents(projects: projects, desk: bridge)
                    case WorkspacePageRegistry.activityName:
                        WorkspacePageRegistry.activity(projects: projects, desk: bridge, selected: watcher.selectedProject?.project)
                    default: WorkspacePageRegistry.overview(projects: projects, desk: bridge)
                    }
                },
                native: native
            )
        } else {
            native()
        }
    }

    private func workspaceBridge() -> WorkspaceDeskBridge {
        var handlers = WorkspaceDeskBridge.Handlers()
        handlers.openProject = { select(.tickets, project: WatchID($0, $0)) }
        handlers.openTicket = openTicket
        handlers.openTriage = { open(.triage($0)) }
        handlers.openWork = { session, project in
            watcher.selectProject(WatchID(project, project), actualAssignee: session)
            mediaProject = nil
            destination = .tickets
        }
        handlers.openInbox = { project, kind, id, query in
            if let project, let kind, let id { routes.openInbox(project: project, kind: kind, id: id) }
            else if kind == nil, id == nil {
                if watcher.navigation.current != nil { watcher.close() }
                mediaProject = nil
                routes.state?.needsYou.list(project: project, query: query)
                destination = .needsYou
            }
        }
        handlers.openAgent = { target in
            guard destination == .agents, agentSheet == nil, target.current != nil else { throw PageRefusal() }
            agentSheet = target
        }
        handlers.openSettings = { routes.open(.projectSettings(WatchID($0, $0))) }
        handlers.refresh = watcher.refresh
        let reads = watcher.client.map { AgentReads(client: $0, windowID: routes.state?.windowID) }
        return WorkspaceDeskBridge(handlers: handlers, watcher: watcher, reads: reads)
    }

    @ViewBuilder private var archivedProjectBanner: some View {
        if let project = watcher.project, project.value["archived"].bool == true {
            ArchivedProjectBanner(project: project.value, client: watcher.status == .current ? watcher.client : nil,
                                  refresh: watcher.refresh).padding(Spacing.control)
        }
    }

    private func select(_ next: WorkspaceDestination, project: WatchID?) {
        if watcher.navigation.current != nil { watcher.close() }
        mediaProject = nil
        if next == .tickets { watcher.selectProject(project) }
        if next == .needsYou { routes.state?.needsYou.arrive() }
        destination = next
    }

    private func openNeedsYou(_ request: WatchID?) {
        if let request {
            routes.openInbox(project: request.project, kind: "request", id: request.id)
        } else {
            select(.needsYou, project: nil)
        }
    }

    private func openTicket(_ id: WatchID) { open(.ticket(id)) }

    private func open(_ target: WatchDestination) {
        mediaProject = nil
        if let project = watcher.projects.value?.first(where: { $0.id.project.opaqueID == target.id.project.opaqueID }) {
            watcher.selectProject(project.id)
        }
        destination = .tickets
        watcher.open(target, from: .search)
    }
}
