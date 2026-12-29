import ChecklistOverview
import ChecklistSharedWeb
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import ChecklistWorkspacePeople
import ChecklistWorkspaceSettings
import ChecklistWorkspaceSummary
import SwiftUI

package enum WorkspaceReader {
    case overview, activity, agents, projectInfo(PageProject)

    @MainActor package var name: String {
        switch self {
        case .overview: WorkspacePageRegistry.overviewName
        case .activity: WorkspacePageRegistry.activityName
        case .agents: WorkspacePageRegistry.agentsName
        case .projectInfo: WorkspacePageRegistry.projectInfoName
        }
    }

    var title: String {
        switch self {
        case .overview: "Overview"
        case .activity: "Activity"
        case .agents: "Agents"
        case .projectInfo: "Project Info"
        }
    }

    var hasSearch: Bool {
        switch self {
        case .overview, .activity: true
        case .agents, .projectInfo: false
        }
    }

    @MainActor func registry(projects: [PageProject], desk: WorkspaceDeskBridge, selected: String?) -> PageRegistry {
        switch self {
        case .overview: WorkspacePageRegistry.overview(projects: projects, desk: desk)
        case .activity: WorkspacePageRegistry.activity(projects: projects, desk: desk, selected: selected)
        case .agents: WorkspacePageRegistry.agents(projects: projects, desk: desk)
        case .projectInfo(let project): WorkspacePageRegistry.projectInfo(project: project, desk: desk)
        }
    }
}

package struct WorkspacePagePlace: View {
    let page: WorkspaceReader
    let preference: PagePreference?
    let projects: [PageProject]
    let host: (ChecklistClient?, DesktopEvents?)
    let bridge: WorkspaceDeskBridge
    let selected: String?
    @Environment(\.pageActive) private var pageActive
    @State private var offers = WorkspaceOffers()
    @State private var commands: PageCommands
    @AccessibilityFocusState private var focusOffer: Bool

    package init(
        _ page: WorkspaceReader,
        preference: PagePreference?,
        projects: [PageProject],
        host: (ChecklistClient?, DesktopEvents?),
        desk: (WorkspaceDeskBridge, String?)
    ) {
        self.page = page
        self.preference = preference
        self.projects = projects
        self.host = host
        (bridge, selected) = desk
        _commands = State(initialValue: PageCommands(hasSearch: page.hasSearch))
    }

    package var body: some View {
        if let preference, let client = host.0, let events = host.1 {
            if projects.isEmpty {
                ContentUnavailableView("No projects available", systemImage: "folder",
                                       description: Text("Create a project or check your access."))
            } else {
                content(preference, client: client, events: events)
            }
        } else {
            ContentUnavailableView("\(page.title) unavailable", systemImage: "network.slash",
                                   description: Text("Check your connection and project access."))
        }
    }

    private func content(_ preference: PagePreference, client: ChecklistClient, events: DesktopEvents) -> some View {
        VStack(spacing: Spacing.none) {
            if let offer = offers.pending { offerBar(offer) }
            SharedPage(page.name, in: registry(), projects: projects, host: (client, events),
                       window: (preference, commands))
                .id(ObjectIdentifier(client))
                .onChange(of: pageActive) { _, active in if !active { offers.cancel() } }
                .onDisappear { offers.cancel() }
                .overlay {
                    if pageActive {
                        Color.clear.frame(width: 0, height: 0).allowsHitTesting(false).accessibilityHidden(true)
                            .focusedSceneValue(\.sharedPage, commands)
                    }
                }
        }
    }

    private func registry() -> PageRegistry {
        bridge.offers = offers
        return page.registry(projects: projects, desk: bridge, selected: selected)
    }

    private func offerBar(_ offer: WorkspaceOffers.Offer) -> some View {
        HStack {
            Button(offer.title) { offers.resolve(offer.id, confirmed: true) }
                .accessibilityFocused($focusOffer)
            Button("Cancel") { offers.resolve(offer.id, confirmed: false) }.keyboardShortcut(.cancelAction)
        }.id(offer.id).onAppear { focusOffer = true }
    }
}

@MainActor @Observable
package final class WorkspaceOffers {
    struct Offer {
        let id = UUID()
        let title: String
        let deadline: ContinuousClock.Instant
        let action: @MainActor (Bool) -> Void
    }
    private(set) var pending: Offer?
    @ObservationIgnored private var timer: Task<Void, Never>?

    func show(_ title: String, for lifetime: Duration = .seconds(30), action: @escaping @MainActor (Bool) -> Void) {
        cancel()
        let offer = Offer(title: title, deadline: .now.advanced(by: lifetime), action: action)
        pending = offer
        timer = Task { [weak self, id = offer.id, deadline = offer.deadline] in
            do { try await Task.sleep(until: deadline, clock: .continuous) } catch { return }
            self?.resolve(id, confirmed: false)
        }
    }

    func cancel() {
        if let pending { resolve(pending.id, confirmed: false) }
    }

    func resolve(_ id: UUID, confirmed: Bool) {
        guard let offer = pending, offer.id == id else { return }
        pending = nil
        timer?.cancel()
        timer = nil
        offer.action(confirmed && .now < offer.deadline)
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
        package var openInbox: @MainActor (String?, String?, String?, String?) -> Void = { _, _, _, _ in }
        package var openSettings: @MainActor (String) -> Void = { _ in }
        package var openAgent: (@MainActor (WorkspaceAgentSheet) throws -> Void)?
        package var refresh: @MainActor () -> Void = {}

        package init() {}
    }

    let handlers: Handlers
    private(set) var visibleProjects: Set<PageID> = []
    package var offers: WorkspaceOffers?
    let access: WorkspaceAccess?
    var prepared: WorkspaceAgentSheet?

    package init(handlers: Handlers, watcher: WatchModel? = nil, reads: (any LegacyAgentReads)? = nil) {
        self.handlers = handlers
        access = watcher.flatMap { WorkspaceAccess(watcher: $0, reads: reads) }
    }

    package func keep(_ projects: Set<PageID>) {
        if projects != visibleProjects {
            prepared = nil
        }
        offers?.cancel()
        visibleProjects = projects
    }
    package func reread() {
        offers?.cancel()
        handlers.refresh()
    }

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

    package func openInbox(project: PageID?, kind: String?, id: PageID?, query: String?) {
        if let project, !visibleProjects.contains(project) { return }
        handlers.openInbox(project?.text, kind, id?.text, query)
    }

    package func openSettings(project: PageID) {
        guard let authority = try? checked(project) else { return }
        guard let target = WorkspaceSettingsHandoff.resolve(
            projectID: project.text, visibleProjects: authority.watcher.projects.value ?? [], connected: true
        ) else { return }
        handlers.openSettings(target.projectID)
    }

    package func offer(_ title: String, action: @escaping @MainActor () -> Void) {
        offers?.show(title) { if $0 { action() } }
    }

    private func grants() throws -> [PageID: WatchValue] {
        let authority = try checked(nil)
        var grants: [PageID: WatchValue] = [:]
        for row in authority.watcher.projects.value ?? [] {
            let project = PageID(row.id.project)
            if visibleProjects.contains(project) { grants[project] = row.value["grant_generation"] }
        }
        guard grants.count == visibleProjects.count else { throw PageRefusal() }
        return grants
    }

    package func offerClear(_ action: @escaping @MainActor (Bool) -> Void) {
        guard let offers, let before = try? grants() else { return action(false) }
        offers.show("Clear completed tickets") { [weak self] confirmed in
            action(confirmed && (try? self?.grants()) == before)
        }
    }

    package static func projectInfo(
        watcher: WatchModel,
        close: @escaping @MainActor () -> Void,
        settings: @escaping @MainActor (String) -> Void,
        refresh: @escaping @MainActor () -> Void
    ) -> WorkspaceDeskBridge {
        var handlers = Handlers()
        handlers.openProject = { _ in close() }
        handlers.openSettings = settings
        handlers.refresh = refresh
        return WorkspaceDeskBridge(handlers: handlers, watcher: watcher)
    }
}

package struct ProjectInfoPlace: View {
    let project: PageProject
    let preference: PagePreference?
    let host: (ChecklistClient?, DesktopEvents?)
    let bridge: WorkspaceDeskBridge

    package init(
        project: PageProject,
        preference: PagePreference?,
        host: (ChecklistClient?, DesktopEvents?),
        bridge: WorkspaceDeskBridge
    ) {
        self.project = project
        self.preference = preference
        self.host = host
        self.bridge = bridge
    }

    package var body: some View {
        VStack(spacing: Spacing.none) {
            WorkspacePagePlace(.projectInfo(project), preference: preference, projects: [project],
                               host: host, desk: (bridge, project.id))
            if preference != nil, host.1 != nil, let client = host.0,
               let access = bridge.access, client === access.client,
               let row = try? access.row(PageID(project.id)) {
                AgentRuleControl(project: row, client: client, refresh: bridge.handlers.refresh)
                    .id(ObjectIdentifier(client))
                    .id(row.value["grant_generation"].display)
            }
        }
        .id(PageID(project.id))
    }
}
