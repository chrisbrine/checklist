import ChecklistOverview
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
    let makeRegistry: (WorkspaceOffers) -> PageRegistry
    @State private var offers = WorkspaceOffers()
    let native: () -> Native
    @State private var commands: PageCommands

    package init(
        _ spec: WorkspacePageSpec,
        projects: [PageProject],
        host: (ChecklistClient?, DesktopEvents?),
        registry: @escaping (WorkspaceOffers) -> PageRegistry,
        @ViewBuilder native: @escaping () -> Native
    ) {
        self.spec = spec
        self.projects = projects
        (self.client, self.events) = host
        self.makeRegistry = registry
        self.native = native
        _commands = State(initialValue: PageCommands(hasSearch: spec.hasSearch))
    }

    @AccessibilityFocusState private var focusOffer: Bool

    private var showsShared: Bool {
        spec.preference.shared && client != nil && events != nil && !projects.isEmpty
    }

    package var body: some View {
        VStack(spacing: Spacing.none) {
            switchBar
            if showsShared, let client, let events {
                if let offer = offers.pending { offerBar(offer) }
                SharedPage(
                    spec.pageName,
                    in: makeRegistry(offers),
                    projects: projects,
                    host: (client, events),
                    window: (spec.preference, commands)
                )
                .id(ObjectIdentifier(client))
                .onDisappear { offers.cancel() }
                .focusedSceneValue(\.sharedPage, commands)
            } else {
                native()
            }
        }
    }

    private func offerBar(_ offer: WorkspaceOffers.Offer) -> some View {
        HStack {
            Button(offer.title) { offers.resolve(offer.id, confirmed: true) }
                .accessibilityFocused($focusOffer)
            Button("Cancel") { offers.resolve(offer.id, confirmed: false) }.keyboardShortcut(.cancelAction)
        }.id(offer.id).onAppear { focusOffer = true }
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
                registry: { offers in
                    bridge.offers = offers
                    return WorkspacePageRegistry.projectInfo(project: project, desk: bridge)
                },
                native: native
            )
        } else {
            native()
        }
    }
}
