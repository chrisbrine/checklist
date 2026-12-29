import ChecklistMedia
import ChecklistNeedsYou
import ChecklistNeedsYouPlace
import ChecklistOwner
import ChecklistSharedWeb
import ChecklistStyle
import ChecklistTicketPages
import ChecklistTransport
import ChecklistWatchCore
import ChecklistWorkspaceAdminHost
import ChecklistWorkspacePages
import Foundation
import Observation

@MainActor @Observable
package final class WorkspaceWindowState {
    package let windowID: UUID?
    package let preferences: UserDefaults
    package let sharedMedia: PagePreference
    package let ticketPages: TicketPagePreferences
    package let needsYou: NeedsYouVisit
    package let workspacePages: WorkspacePagePreferences
    package let administration: AdminPreferences
    package let webStore = SharedPage.WebStore()
    package let watcher: WatchModel
    package let inbox: OwnerInboxModel
    package var destination = WorkspaceDestination.tickets
    package var mediaProject: OpaqueID? {
        didSet {
            // When the connection closes the workspace, the owner did not leave. The window opens Media review again afterwards.
            if oldValue != nil, mediaProject != oldValue, watcher.available { sharedMedia.leave() }
            if mediaProject != oldValue { mediaLink = nil }
        }
    }
    package private(set) var mediaLink: MediaReviewLink?
    package var sheet: WorkspaceSheet?
    package var noteLink: OwnerNoteLink?

    private static let navigationKey = "workspace.navigation.v1"
    private var synchronizedScope: InstallationScope?
    private weak var synchronizedClient: ChecklistClient?

    package init(windowID: UUID?, preferences: UserDefaults) {
        self.windowID = windowID
        self.preferences = preferences
        sharedMedia = PagePreference(window: windowID, defaults: preferences)
        ticketPages = TicketPagePreferences(window: windowID, defaults: preferences)
        needsYou = NeedsYouVisit(window: windowID, defaults: preferences)
        workspacePages = WorkspacePagePreferences(window: windowID, defaults: preferences)
        administration = AdminPreferences(window: windowID, defaults: preferences)
        watcher = WatchModel(windowID: windowID)
        inbox = OwnerInboxModel(windowID: windowID)
    }

    package var captureDraftKey: String { windowID?.uuidString.lowercased() ?? "primary" }
    package var reviewsMedia: Bool { mediaProject != nil && mediaProject == watcher.selectedProject?.project.opaqueID }

    package var navigation: WorkspaceWindowNavigation { .init(destination: destination, watcher: watcher, mediaProject: mediaProject) }

    package var restoreKey: WorkspaceWindowRestoreKey {
        .init(status: watcher.status, hasRoster: watcher.projects.value != nil, client: watcher.client.map(ObjectIdentifier.init))
    }

    /// The connection closed the workspace. Its place on the shared page waits for the next connection, but not after a revocation.
    private func closeWorkspace() {
        synchronizedScope = nil
        synchronizedClient = nil
        webStore.reset()
        destination = .tickets
        mediaProject = nil
        if watcher.status == .revoked {
            sharedMedia.leave()
            ticketPages.leave()
            needsYou.preference.leave()
            workspacePages.leaveAll()
            for page in [administration.settings, administration.storage, administration.intake, administration.rounds] { page.leave() }
        }
    }

    package func restoreNavigation() async {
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

    package func saveNavigation() {
        guard watcher.status == .current, watcher.client === synchronizedClient,
              let synchronizedScope else { return }
        let snapshot = WorkspaceWindowSnapshot(installation: synchronizedScope, navigation: navigation)
        if let data = try? JSONEncoder().encode(snapshot) { preferences.set(data, forKey: Self.navigationKey) }
    }

    package func openInbox(project: String, kind: String, id: String) {
        if kind == "media" { return openMediaReview(project: project, take: id) }
        openInbox(OwnerInboxTarget(project: project, kind: kind, id: id))
    }

    /// Keep the review from the alert, even if the request has since moved to another review.
    package func openInbox(_ target: OwnerInboxTarget?) {
        guard let target else { return }
        needsYou.followInbox(target)
        mediaProject = nil
        destination = .needsYou
    }

    package func openRetainedRound(project: String, round: String) {
        guard !round.isEmpty, !project.isEmpty, watcher.status == .current,
              watcher.projects.value?.contains(where: { $0.id.project.opaqueID == project.opaqueID }) == true else { return }
        openMediaReview(project: project, take: "", round: round)
    }

    /// Media decisions live in the project's Media review.
    package func openMediaReview(project: String, take: String, round: String? = nil) {
        if watcher.navigation.current != nil { watcher.close() }
        watcher.selectProject(WatchID(project, project))
        mediaProject = project.opaqueID
        let normalizedRound = round.flatMap { $0.isEmpty ? nil : $0 }
        mediaLink = MediaReviewLink(take: take, round: normalizedRound)
        sharedMedia.leave()
        destination = .tickets
    }

    package func openTicket(_ ticket: WatchID) {
        mediaProject = nil
        if let project = watcher.projects.value?.first(where: { $0.id.project.opaqueID == ticket.project.opaqueID }) {
            watcher.selectProject(project.id)
        }
        destination = .tickets
        watcher.open(.ticket(ticket), from: .search)
    }
}

package struct WorkspaceWindowRestoreKey: Equatable {
    package let status: StreamStatus
    package let hasRoster: Bool
    package let client: ObjectIdentifier?
}
