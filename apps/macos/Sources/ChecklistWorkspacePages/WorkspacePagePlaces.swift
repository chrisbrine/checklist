import ChecklistSharedWeb
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import ChecklistWorkspacePeople
import ChecklistWorkspaceSettings
import ChecklistWorkspaceSummary
import SwiftUI

/// Compact configuration passed to `WorkspacePagePlace` (keeps initializer arguments <= 5).
package struct WorkspacePageSpec {
    package let pageName: String
    package let switchTitle: String
    package let preference: PagePreference
    package let hasSearch: Bool

    package init(
        pageName: String,
        switchTitle: String,
        preference: PagePreference,
        hasSearch: Bool = false
    ) {
        self.pageName = pageName
        self.switchTitle = switchTitle
        self.preference = preference
        self.hasSearch = hasSearch
    }
}

/// Generic Shared|Native shell for any CL-865 workspace page.
/// Defaults to Native and falls back automatically when no client/events or projects exist.
package struct WorkspacePagePlace<Native: View>: View {
    let spec: WorkspacePageSpec
    let projects: [PageProject]
    let client: ChecklistClient?
    let events: DesktopEvents?
    let makeRegistry: () -> PageRegistry
    let native: () -> Native
    @State private var commands: PageCommands

    package init(
        _ spec: WorkspacePageSpec,
        projects: [PageProject],
        host: (ChecklistClient?, DesktopEvents?),
        registry: @escaping () -> PageRegistry,
        @ViewBuilder native: @escaping () -> Native
    ) {
        self.spec = spec
        self.projects = projects
        (self.client, self.events) = host
        self.makeRegistry = registry
        self.native = native
        _commands = State(initialValue: PageCommands(hasSearch: spec.hasSearch))
    }

    private var showsShared: Bool {
        spec.preference.shared && client != nil && events != nil && !projects.isEmpty
    }

    package var body: some View {
        VStack(spacing: Spacing.none) {
            switchBar
            if showsShared, let client, let events {
                SharedPage(
                    spec.pageName,
                    in: makeRegistry(),
                    projects: projects,
                    host: (client, events),
                    window: (spec.preference, commands)
                )
                .id(ObjectIdentifier(client))
                .focusedSceneValue(\.sharedPage, commands)
            } else {
                native()
            }
        }
    }

    private var switchBar: some View {
        HStack {
            Text(spec.preference.reason ?? "")
                .foregroundStyle(.secondary)
                .accessibilityAddTraits(.isStaticText)
            Spacer(minLength: 0)
            if events != nil {
                PageSwitch(preference: spec.preference, page: spec.switchTitle)
            }
        }
        .padding(.horizontal, Spacing.section)
        .padding(.top, Spacing.small)
    }
}

/// Typed desk bridge connecting `AgentsSurface`, `ActivitySurface`, `OverviewSurface`, and
/// `ProjectInfoSurface` back to native window navigation and `ChecklistWorkspaceSettings`.
@MainActor
package final class WorkspaceDeskBridge: PeopleDesk, ActivityDesk, OverviewDesk, ProjectInfoDesk {
    package struct Handlers {
        package var openProject: @MainActor (String) -> Void = { _ in }
        package var openTicket: @MainActor (WatchID) -> Void = { _ in }
        package var openTriage: @MainActor (WatchID) -> Void = { _ in }
        package var openWork: @MainActor (String, String) -> Void = { _, _ in }
        package var openInbox: @MainActor (String?, String?, String?) -> Void = { _, _, _ in }
        package var openSettings: @MainActor (String) -> Void = { _ in }
        package var clearDigest: @MainActor (String?) async throws -> String = { _ in
            ISO8601DateFormatter().string(from: Date())
        }
        package var refresh: @MainActor () -> Void = {}

        package init() {}
    }

    private let handlers: Handlers
    private var visibleProjects: Set<PageID> = []
    private var visibleRows: [WatchRow] = []
    package private(set) var pendingOffer: (title: String, action: @MainActor () -> Void)?

    package init(handlers: Handlers, visibleRows: [WatchRow] = []) {
        self.handlers = handlers
        self.visibleRows = visibleRows
    }

    package func sheets() async -> Set<String> { [] }
    package func keep(_ projects: Set<PageID>) { visibleProjects = projects }
    package func reread() { handlers.refresh() }

    package func openProject(_ project: PageID) {
        guard visibleProjects.contains(project) else { return }
        handlers.openProject(project.text)
    }

    package func openTicket(_ ticket: PageID, in project: PageID) {
        guard visibleProjects.contains(project) else { return }
        handlers.openTicket(WatchID(project.text, ticket.text))
    }

    package func openTriage(_ triage: PageID, in project: PageID) {
        guard visibleProjects.contains(project) else { return }
        handlers.openTriage(WatchID(project.text, triage.text))
    }

    package func openWork(session: PageID, in project: PageID) {
        guard visibleProjects.contains(project) else { return }
        handlers.openWork(session.text, project.text)
    }

    package func openInbox(project: PageID?, kind: String?, id: PageID?) {
        if let project, !visibleProjects.contains(project) { return }
        handlers.openInbox(project?.text, kind, id?.text)
    }

    package func openSettings(project: PageID) {
        guard visibleProjects.contains(project) else { return }
        guard let target = WorkspaceSettingsHandoff.resolve(
            projectID: project.text, visibleProjects: visibleRows, connected: true
        ) else { return }
        handlers.openSettings(target.projectID)
    }

    package func openSheet(_ sheet: String, project: PageID?, machine: PageID?, session: PageID?) {
        if let project, !visibleProjects.contains(project) { return }
        if sheet == "project_settings", let project { openSettings(project: project) }
        _ = (machine, session)
    }

    package func clearDigest(project: PageID?) async throws -> String {
        if let project, !visibleProjects.contains(project) { throw PageRefusal() }
        return try await handlers.clearDigest(project?.text)
    }

    package func offer(_ title: String, action: @escaping @MainActor () -> Void) {
        pendingOffer = (title, action)
    }

    package static func projectInfo(
        visibleRows: [WatchRow],
        close: @escaping @MainActor () -> Void,
        settings: @escaping @MainActor (String) -> Void,
        refresh: @escaping @MainActor () -> Void
    ) -> WorkspaceDeskBridge {
        var handlers = Handlers()
        handlers.openProject = { _ in close() }
        handlers.openSettings = settings
        handlers.refresh = refresh
        return WorkspaceDeskBridge(handlers: handlers, visibleRows: visibleRows)
    }
}

/// Compact helper keeping `WatchDetailView.swift` well under the 400-line file cap.
package struct ProjectInfoPlace<Native: View>: View {
    let project: PageProject
    let preference: PagePreference?
    let host: (ChecklistClient?, DesktopEvents?)
    let bridge: WorkspaceDeskBridge
    let native: () -> Native

    package init(
        project: PageProject,
        preference: PagePreference?,
        host: (ChecklistClient?, DesktopEvents?),
        bridge: WorkspaceDeskBridge,
        @ViewBuilder native: @escaping () -> Native
    ) {
        self.project = project
        self.preference = preference
        self.host = host
        self.bridge = bridge
        self.native = native
    }

    package var body: some View {
        if let preference {
            WorkspacePagePlace(
                WorkspacePageSpec(pageName: WorkspacePageRegistry.projectInfoName, switchTitle: "Project Info", preference: preference),
                projects: [project],
                host: host,
                registry: { WorkspacePageRegistry.projectInfo(project: project, desk: bridge) },
                native: native
            )
        } else {
            native()
        }
    }
}
