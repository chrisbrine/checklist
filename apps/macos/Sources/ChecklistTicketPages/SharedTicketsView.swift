import ChecklistSharedTickets
import ChecklistSharedWeb
import ChecklistStyle
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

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

    private var projects: [PageProject] {
        (watcher.projects.value ?? []).map { PageProject(id: $0.id.project, name: $0.title) }
    }

    private var isShared: Bool {
        activePreference.shared && events != nil && watcher.status == .current
            && watcher.client != nil && !projects.isEmpty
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
        .onChange(of: isShared, initial: true) { _, shared in
            watcher.suppressListingReads = shared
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

    private var projects: [PageProject] {
        (watcher.projects.value ?? []).map { PageProject(id: $0.id.project, name: $0.title) }
    }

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
            if let stripView = host.router.strip?.stripView {
                stripView
            }
        }
        .focusedSceneValue(\.sharedPage, host.commands)
        .task { await host.refreshScope() }
        .sheet(item: Binding(get: { host.router.activeForm }, set: { if $0 == nil { host.router.dismissForm() } })) { form in
            form.view
        }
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
