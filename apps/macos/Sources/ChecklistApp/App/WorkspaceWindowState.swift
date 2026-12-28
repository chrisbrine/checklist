import ChecklistMedia
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import ChecklistWorkspaceAdminHost
import Foundation
import Observation

@MainActor @Observable
final class WorkspaceWindowState {
    let windowID: UUID?
    let preferences: UserDefaults
    let sharedMedia: PagePreference
    let ticketPages: TicketPagePreferences
    let needsYou: NeedsYouVisit
    let workspacePages: WorkspacePagePreferences
    let administration: AdminPreferences
    let watcher: WatchModel
    let inbox: OwnerInboxModel
    let agents: AgentsModel
    var destination = WorkspaceDestination.tickets
    var mediaProject: OpaqueID? {
        didSet {
            // When the connection closes the workspace, the owner did not leave. The window opens Media review again afterwards.
            if oldValue != nil, mediaProject != oldValue, watcher.available { sharedMedia.leave() }
            if mediaProject == nil { mediaLink = nil }
        }
    }
    private(set) var mediaLink: MediaReviewLink?
    var sheet: WorkspaceSheet?
    var inboxLink: OwnerInboxLink?
    var noteLink: OwnerNoteLink?

    private static let navigationKey = "workspace.navigation.v1"
    private var synchronizedScope: InstallationScope?
    private weak var synchronizedClient: ChecklistClient?

    init(windowID: UUID?, preferences: UserDefaults) {
        self.windowID = windowID
        self.preferences = preferences
        sharedMedia = PagePreference(window: windowID, defaults: preferences)
        ticketPages = TicketPagePreferences(window: windowID, defaults: preferences)
        needsYou = NeedsYouVisit(window: windowID, defaults: preferences)
        workspacePages = WorkspacePagePreferences(window: windowID, defaults: preferences)
        administration = AdminPreferences(window: windowID, defaults: preferences)
        watcher = WatchModel(windowID: windowID)
        inbox = OwnerInboxModel(windowID: windowID)
        agents = AgentsModel(windowID: windowID)
    }

    var captureDraftKey: String { windowID?.uuidString.lowercased() ?? "primary" }
    var reviewsMedia: Bool { mediaProject != nil && mediaProject == watcher.selectedProject?.project.opaqueID }

    var navigation: WorkspaceWindowNavigation { .init(destination: destination, watcher: watcher, mediaProject: mediaProject) }

    var restoreKey: WorkspaceWindowRestoreKey {
        .init(status: watcher.status, hasRoster: watcher.projects.value != nil, client: watcher.client.map(ObjectIdentifier.init))
    }

    /// The connection closed the workspace. Its place on the shared page waits for the next connection, but not after a revocation.
    private func closeWorkspace() {
        synchronizedScope = nil
        synchronizedClient = nil
        destination = .tickets
        mediaProject = nil
        if watcher.status == .revoked {
            sharedMedia.leave()
            ticketPages.leave()
            workspacePages.leaveAll()
            for page in [administration.settings, administration.storage, administration.intake, administration.rounds] { page.leave() }
        }
    }

    func restoreNavigation() async {
        if !watcher.available { closeWorkspace() }
        let before = navigation
        guard watcher.status == .current, let client = watcher.client, watcher.projects.value != nil,
              let scope = try? await client.currentScope() else { return }
        guard !Task.isCancelled, watcher.client === client, watcher.status == .current,
              let projects = watcher.projects.value else { return }
        guard synchronizedClient !== client || synchronizedScope != scope else { return }
        synchronizedScope = scope
        synchronizedClient = client
        guard navigation == before else { saveNavigation(); return }
        reopen(scope, visibleProjects: projects)
    }

    private func reopen(_ scope: InstallationScope, visibleProjects projects: [WatchRow]) {
        if let navigation = WorkspaceWindowSnapshot.read(preferences.data(forKey: Self.navigationKey), installation: scope) {
            destination = navigation.restore(watcher, visibleProjects: projects)
            mediaProject = navigation.restoredMediaProject(watcher, visibleProjects: projects)
        }
        if mediaProject == nil { sharedMedia.leave() }
    }

    func saveNavigation() {
        guard watcher.status == .current, watcher.client === synchronizedClient,
              let synchronizedScope else { return }
        let snapshot = WorkspaceWindowSnapshot(installation: synchronizedScope, navigation: navigation)
        if let data = try? JSONEncoder().encode(snapshot) { preferences.set(data, forKey: Self.navigationKey) }
    }

    func openInbox(project: String, kind: String, id: String) {
        if kind == "media" { return openMediaReview(project: project, take: id) }
        openInbox(OwnerInboxTarget(project: project, kind: kind, id: id))
    }

    /// One request on both pages. The review of an alert goes along, because the request can belong to another one by now.
    func openInbox(_ target: OwnerInboxTarget?) {
        guard let target else { return }
        inboxLink = OwnerInboxLink(target: target)
        needsYou.follow(target.requestTarget)
        mediaProject = nil
        destination = .needsYou
    }

    /// Media decisions live in the project's Media review, not in Needs You.
    private func openMediaReview(project: String, take: String) {
        if watcher.navigation.current != nil { watcher.close() }
        watcher.selectProject(WatchID(project, project))
        mediaProject = project.opaqueID
        mediaLink = MediaReviewLink(take: take)
        sharedMedia.leave()
        destination = .tickets
    }

    func openTicket(_ ticket: WatchID) {
        mediaProject = nil
        if let project = watcher.projects.value?.first(where: { $0.id.project.opaqueID == ticket.project.opaqueID }) {
            watcher.selectProject(project.id)
        }
        destination = .tickets
        watcher.open(.ticket(ticket), from: .search)
    }
}

struct WorkspaceWindowRestoreKey: Equatable {
    let status: StreamStatus
    let hasRoster: Bool
    let client: ObjectIdentifier?
}
