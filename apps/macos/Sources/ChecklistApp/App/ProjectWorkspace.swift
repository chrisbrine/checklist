import ChecklistMedia
import ChecklistTransport
import SwiftUI

struct ProjectWorkspace: View {
    let watcher: WatchModel
    let connectionLabel: String
    @Binding var mediaProject: OpaqueID?
    let openTicket: (WatchID) -> Void

    @State private var verifiedMedia: VerifiedProjectMedia?
    @Environment(\.workspaceRoutes) private var routes
    @Environment(\.mediaReviewLink) private var mediaLink
    @Environment(\.pageActive) private var pageActive
    @State private var reader = UUID()
    @State private var ticketsVisited = false

    private var showsLinkedDetail: Bool { TicketLinkedDetail.handles(watcher.navigation.current?.destination) }
    private var wantsTickets: Bool { !reviewingMedia && !showsLinkedDetail }

    private var activeMedia: (scope: ProjectMediaScope, configuration: ProjectMediaConfiguration, client: ChecklistClient)? {
        guard reviewingMedia, let configuration, let scope, let client = watcher.client else { return nil }
        return (scope, configuration, client)
    }

    var body: some View {
        VStack(spacing: Spacing.none) {
            if watcher.selectedProject != nil { tabs }
            ZStack {
                ticketsLayer
                if let activeMedia {
                    media(activeMedia.scope, activeMedia.configuration, activeMedia.client)
                } else if showsLinkedDetail {
                    TicketLinkedDetail(model: watcher)
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .onChange(of: wantsTickets, initial: true) { _, wants in if wants { ticketsVisited = true } }
        .task(id: read) { await readMedia() }
        .onChange(of: watcher.navigation.current?.destination) { _, target in
            if target != nil { mediaProject = nil }
        }
    }

    @ViewBuilder private var ticketsLayer: some View {
        if let ticketPages = routes.state?.ticketPages, ticketsVisited || wantsTickets {
            let ticketsActive = pageActive && activeMedia == nil && !showsLinkedDetail
            SharedTicketsView(watcher: watcher, preferences: ticketPages,
                              events: routes.runtime?.connection.desktopEvents, callbacks: ticketCallbacks)
                .modifier(LinkedTicketNotePresenter(model: watcher))
                .environment(\.pageActive, ticketsActive)
                .opacity(ticketsActive ? 1 : 0)
                .allowsHitTesting(ticketsActive)
                .accessibilityHidden(!ticketsActive)
        } else if wantsTickets {
            ContentUnavailableView("Tickets unavailable", systemImage: "checklist", description: Text(connectionLabel))
        }
    }

    private func media(_ scope: ProjectMediaScope, _ configuration: ProjectMediaConfiguration, _ client: ChecklistClient) -> some View {
        MediaPage(watcher: watcher, configuration: configuration,
                  host: (client, routes.state?.sharedMedia, routes.runtime?.connection.desktopEvents))
            .id(scope)
    }

    private var tabs: some View {
        ProjectWorkspaceTabs(selected: watcher.tab, mediaSelected: reviewingMedia && configuration != nil,
                             allowsMedia: configuration != nil, waiting: configuration?.waiting, chooseTab: chooseTab,
                             chooseMedia: { mediaProject = watcher.selectedProject?.project.opaqueID },
                             detailOpen: watcher.navigation.current != nil)
    }

    private var ticketCallbacks: TicketPageCallbacks {
        var callbacks = TicketPageCallbacks()
        callbacks.openRequest = { project, id in routes.openInbox(project: project, kind: "request", id: id) }
        callbacks.openProject = { watcher.open(.project($0)) }
        callbacks.openProjectSettings = { id, work in routes.open(work ? .projectWorkSettings(id) : .projectSettings(id)) }
        callbacks.reconnect = routes.reconnect
        callbacks.connectionLabel = connectionLabel
        callbacks.openTicket = openTicket
        return callbacks
    }

    private func chooseTab(_ tab: WatchTab) {
        mediaProject = nil
        watcher.selectTab(tab)
    }

    private var scope: ProjectMediaScope? {
        guard watcher.status == .current, let client = watcher.client, let project = watcher.project else { return nil }
        return .init(client: ObjectIdentifier(client), project: project.id, grant: watcher.iconScopeRevision)
    }

    private var read: ProjectMediaRead? { scope.map { .init(scope: $0, revision: watcher.mediaInvalidationID) } }

    private var reviewingMedia: Bool { mediaProject != nil && mediaProject == watcher.selectedProject?.project.opaqueID }

    // A disabled review type can still have rounds reached from the project's history.
    private var retainedRound: Bool { reviewingMedia && mediaLink?.round != nil }

    private var configuration: ProjectMediaConfiguration? {
        guard let verifiedMedia, verifiedMedia.scope == scope,
              verifiedMedia.configuration.isEnabled || retainedRound else { return nil }
        return verifiedMedia.configuration
    }

    private func readMedia() async {
        guard let read, let client = watcher.client else { return }
        do {
            let configuration = try await ProjectMediaConfiguration.read(
                project: read.scope.project.project, client: client, namespace: reader.uuidString, countingTakes: true
            )
            try Task.checkCancellation()
            guard self.read == read else { return }
            verifiedMedia = .init(scope: read.scope, configuration: configuration)
            watcher.needsMedia = configuration.lacksCount
            if reviewingMedia, self.configuration == nil { mediaProject = nil }
        } catch is CancellationError {
            // A change ended this read. That is no failure, so the tab and the round stay until the next read.
            if !Task.isCancelled { watcher.joinMediaChange() }
        } catch {
            guard !Task.isCancelled, self.read == read else { return }
            verifiedMedia = nil
            watcher.needsMedia = true
            if reviewingMedia { mediaProject = nil }
        }
    }
}

private struct ProjectMediaScope: Hashable {
    let client: ObjectIdentifier
    let project: WatchID
    let grant: Int
}

private struct ProjectMediaRead: Equatable {
    let scope: ProjectMediaScope
    let revision: UUID
}

private struct VerifiedProjectMedia {
    let scope: ProjectMediaScope
    let configuration: ProjectMediaConfiguration
}

struct ProjectWorkspaceTabs: View {
    let selected: WatchTab
    let mediaSelected: Bool
    let allowsMedia: Bool
    var waiting: MediaWaiting?
    let chooseTab: (WatchTab) -> Void
    let chooseMedia: () -> Void

    var detailOpen = false

    var body: some View {
        VStack(spacing: Spacing.none) {
            bar
            Divider()
        }
    }

    private var bar: some View {
        HStack(spacing: Spacing.tight) {
            ForEach(WatchTab.allCases, id: \.self) { tab in
                WorkspaceTabButton(tab.rawValue, selected: !mediaSelected && tab == selected) { chooseTab(tab) }
                    .disabled(detailOpen)
            }
            if allowsMedia {
                WorkspaceTabButton("Media review", selected: mediaSelected, waiting: waiting?.tab, action: chooseMedia)
                    .disabled(detailOpen)
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, Spacing.section)
    }
}
