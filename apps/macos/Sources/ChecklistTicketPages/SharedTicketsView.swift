import ChecklistEditPanels
import ChecklistSharedTickets
import ChecklistSharedWeb
import ChecklistStyle
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import ChecklistWatchCore
import SwiftUI

extension WatchModel {
    var ticketPageProjects: [PageProject] {
        (projects.value ?? []).map {
            PageProject(id: $0.id.project, name: $0.title, archived: $0.value["archived"].bool == true)
        }
    }
}

/// Hosts either the shared Tickets/Epics page or the native `WatchView`.
/// When the active page's switch is Native, no `SharedPage` or `WKWebView` is mounted.
package struct SharedTicketsView<Native: View>: View {
    private let watcher: WatchModel
    private let preferences: TicketPagePreferences
    private let events: DesktopEvents?
    private let callbacks: TicketPageCallbacks
    private let native: Native

    package init(
        watcher: WatchModel,
        preferences: TicketPagePreferences,
        events: DesktopEvents?,
        callbacks: TicketPageCallbacks = .init(),
        @ViewBuilder native: () -> Native
    ) {
        self.watcher = watcher
        self.preferences = preferences
        self.events = events
        self.callbacks = callbacks
        self.native = native()
    }

    private var activePreference: PagePreference { preferences.preference(for: watcher.tab) }

    private var isShared: Bool {
        switch watcher.navigation.current?.destination {
        case .project, .evidence: return false
        default:
            return activePreference.shared && events != nil && watcher.status == .current
                && watcher.client != nil && !watcher.ticketPageProjects.isEmpty
        }
    }

    package var body: some View {
        VStack(spacing: Spacing.none) {
            if watcher.selectedProject == nil && events != nil {
                allTicketsBar
                Divider()
            }
            if let reason = activePreference.reason {
                Text(reason)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, Spacing.section)
                    .padding(.vertical, Spacing.small)
                    .accessibilityAddTraits(.isStaticText)
            }
            if isShared, let client = watcher.client, let events {
                SharedTicketsMounted(
                    watcher: watcher,
                    client: client,
                    events: events,
                    preference: activePreference,
                    callbacks: callbacks
                )
                .id(SharedMountKey(client: ObjectIdentifier(client), tab: activeTabKey))
            } else {
                native
            }
        }
        .onChange(of: isShared, initial: true) { wasShared, shared in
            watcher.suppressListingReads = shared
            if wasShared, !shared, watcher.status == .current { watcher.refresh() }
        }
        .onDisappear {
            watcher.suppressListingReads = false
        }
    }

    private var activeTabKey: String { watcher.tab == .epics ? "epics" : "tickets" }

    private var allTicketsBar: some View {
        HStack {
            Spacer(minLength: 0)
            PageSwitch(preference: preferences.tickets, page: "Tickets")
        }
        .padding(.horizontal, Spacing.section)
        .padding(.vertical, Spacing.small)
    }
}

private struct SharedMountKey: Hashable {
    let client: ObjectIdentifier
    let tab: String
}

private struct SharedTicketsMounted: View {
    let watcher: WatchModel
    let client: ChecklistClient
    let events: DesktopEvents
    let preference: PagePreference
    let callbacks: TicketPageCallbacks
    @State private var host: TicketPageHost

    init(
        watcher: WatchModel,
        client: ChecklistClient,
        events: DesktopEvents,
        preference: PagePreference,
        callbacks: TicketPageCallbacks
    ) {
        self.watcher = watcher
        self.client = client
        self.events = events
        self.preference = preference
        self.callbacks = callbacks
        _host = State(initialValue: TicketPageHost(
            client: client, watcher: watcher, preference: preference, callbacks: callbacks
        ))
    }

    private var projects: [PageProject] { watcher.ticketPageProjects }

    private var start: TicketsSurfaceStart {
        TicketsSurfaceStart(
            tab: watcher.tab == .epics ? "epics" : "tickets",
            projectID: watcher.selectedProject?.project
        )
    }

    var body: some View {
        VStack(spacing: Spacing.none) {
            if let notice = host.router.notice {
                noticeBanner(notice)
            }
            pageLayer
                .dropDestination(for: URL.self) { urls, _ in host.drop(urls) }
            TicketUndoStripView(store: host.edits.receipts, client: client,
                                onShowAgain: { _ = host.router.receive($0) },
                                onRefresh: { host.commands.ask(.refresh) })
            if let stripView = host.router.strip?.stripView {
                stripView
            }
        }
        .focusedSceneValue(\.sharedPage, host.commands)
        .onChange(of: host.windowAdapter.state) { _, _ in
            host.windowAdapter.follow(host.commands, projects: projects)
        }
        .onDisappear { host.windowAdapter.cancelRemoval() }
        .alert("Remove saved view?", isPresented: removingView, presenting: host.windowAdapter.removal) { _ in
            Button("Cancel", role: .cancel) { host.windowAdapter.cancelRemoval() }
            Button("Remove", role: .destructive) { host.windowAdapter.answerRemoval(true) }
        } message: { view in
            Text("Remove “\(TicketPanelText.plain(view.name))” from this Mac? Your tickets stay the same.")
        }
        .sheet(item: Binding(get: { host.router.activeForm }, set: { if $0 == nil { host.router.dismissForm() } })) { form in
            switch form.intent {
            case .filesAdd, .fileLookup:
                GuardedFileForm(content: form.view)
            default: form.view
            }
        }
    }

    private var removingView: Binding<Bool> {
        Binding(get: { host.windowAdapter.removal != nil }, set: { _ in })
    }

    private var pageLayer: some View {
        GeometryReader { geometry in
            ZStack(alignment: .topLeading) {
                SharedPage(
                    "tickets",
                    in: host.registry(projects: projects, start: start),
                    projects: projects,
                    host: (client, events),
                    window: (preference, host.commands)
                )
                if let menu = host.router.activeRowMenu {
                    rowMenuOverlay(menu, in: geometry.size)
                }
            }
        }
    }

    private func noticeBanner(_ text: String) -> some View {
        HStack {
            Text(text).foregroundStyle(.secondary).accessibilityAddTraits(.isStaticText)
            Spacer(minLength: 0)
            Button("Dismiss") { host.router.notice = nil }.buttonStyle(.borderless)
        }
        .padding(.horizontal, Spacing.section)
        .padding(.vertical, Spacing.small)
    }

    private func rowMenuOverlay(_ menu: TicketRowMenuState, in bounds: CGSize) -> some View {
        let point = TicketPanelPlacement.clamped(anchor: menu.intent.anchor, panelSize: CGSize(width: 180, height: 120), pageBounds: bounds)
        return ZStack(alignment: .topLeading) {
            Color.clear.contentShape(Rectangle()).onTapGesture { host.router.dismissRowMenu() }
            TicketRowMenuView(
                state: menu,
                choose: { action in _ = host.router.chooseRowMenu(action) },
                dismiss: { host.router.dismissRowMenu() }
            )
            .offset(x: point.x, y: point.y)
        }
    }
}

/// These native attachment forms normally inherit their trusted controls from the detail pane.
private struct GuardedFileForm: View {
    let content: AnyView
    @State private var gate = StripGuard()

    var body: some View {
        content
            .environment(\.commitEntry, .page)
            .environment(\.commitGuard, gate)
            .background(StripSurface(gate: gate))
            .onAppear { gate.current = { true } }
    }
}
