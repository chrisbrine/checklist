import ChecklistTransport
import SwiftUI
#if canImport(ChecklistProjectSettings)
import ChecklistProjectSettings
#endif
#if canImport(ChecklistMedia)
import ChecklistMedia
#endif

enum WorkspaceDestination: String, Codable, Equatable {
    case overview, tickets, needsYou, agents, activity, media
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
    @Environment(\.workspaceRoutes) private var routes
    let actions: WorkspaceActions
    @AppStorage("sidebarVisible") private var sidebarVisible = true
    @AppStorage("sidebarWidth") private var sidebarWidth = 224.0
    @State private var backupAttentionReader = UUID()
    @GestureState private var sidebarDrag: CGFloat = 0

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
            ToolbarItem { if destination == .tickets, watcher.navigation.current == nil { createGroup } }
        }
        .modifier(WorkspaceInboxReads(watcher: watcher, inbox: inbox, open: destination == .needsYou))
    }

    private var createGroup: some View {
        CreateGroupButton(kind: watcher.tab == .epics ? .epic : .triage, projects: watcher.projects.value ?? [],
                          initialProject: watcher.selectedProject, client: watcher.status == .current ? watcher.client : nil,
                          onCreated: openCreatedGroup)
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
            OverviewView(watcher: watcher, openTicket: openTicket, openProject: { select(.tickets, project: $0) },
                         openNeedsYou: openNeedsYou)
        case .tickets:
            VStack(spacing: Spacing.none) {
                archivedProjectBanner
                WatchView(model: watcher, connectionLabel: connectionLabel)
            }
        case .activity:
            ActivityView(watcher: watcher, project: watcher.selectedProject)
        case .media:
            mediaPane
        case .agents:
            AgentsView(model: agents, watcher: watcher, openTicket: openTicket, openCurrentWork: { session, project in
                watcher.selectProject(project, actualAssignee: session)
                destination = .tickets
            })
        case .needsYou:
            if watcher.status == .current, let client = watcher.client {
                needsYou(client)
            } else {
                ContentUnavailableView("Needs You unavailable", systemImage: ChecklistSymbol.needsYou,
                                       description: Text(connectionLabel))
            }
        }
    }

    @ViewBuilder private var archivedProjectBanner: some View {
        if let project = watcher.project, project.value["archived"].bool == true {
            ArchivedProjectBanner(project: project.value, client: watcher.status == .current ? watcher.client : nil,
                                  refresh: watcher.refresh).padding(Spacing.control)
        }
    }

    private func needsYou(_ client: ChecklistClient) -> some View {
        VStack(spacing: Spacing.none) {
            StorageBackupAttentionView(client: StorageClient(client, namespace: backupAttentionReader), open: actions.openStorage)
                .id(ObjectIdentifier(client))
            OwnerInboxView(model: inbox, client: client, visibleProjects: visibleProjects, openTicket: openTicket,
                           openProject: { open(.project(WatchID($0, $0))) })
                .environment(\.evidencePlayback, .init(image: { AnyView(EvidenceFramePreview(url: $0)) },
                                                        comparison: EvidenceFramePreview.comparison))
        }
    }

    @ViewBuilder private var mediaPane: some View {
        if watcher.status == .current, let client = watcher.client, let project = watcher.selectedProject,
           visibleProjects?.contains(project.project.opaqueID) == true {
            MediaWorkspace(project: project.project, client: client,
                           sendChunk: { try await $0.send(using: client) }, openTicket: openTicket).id(project)
        } else {
            ContentUnavailableView("Choose a project for Media", systemImage: "photo.on.rectangle.angled")
        }
    }

    private var visibleProjects: Set<OpaqueID>? {
        watcher.projects.value.map { Set($0.map(\.id.project.opaqueID)) }
    }

    private func select(_ next: WorkspaceDestination, project: WatchID?) {
        if watcher.navigation.current != nil { watcher.close() }
        if next == .tickets || (next == .media && project != nil) { watcher.selectProject(project) }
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
        if let project = watcher.projects.value?.first(where: { $0.id.project.opaqueID == target.id.project.opaqueID }) {
            watcher.selectProject(project.id)
        }
        destination = .tickets
        watcher.open(target, from: .search)
    }
}
