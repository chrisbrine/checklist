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

/// The window owns the query and navigation stack even when the connection is interrupted.
package struct SharedTicketsView: View {
    private let watcher: WatchModel
    private let preferences: TicketPagePreferences
    private let events: DesktopEvents?
    private let callbacks: TicketPageCallbacks

    package init(
        watcher: WatchModel,
        preferences: TicketPagePreferences,
        events: DesktopEvents?,
        callbacks: TicketPageCallbacks = .init()
    ) {
        self.watcher = watcher
        self.preferences = preferences
        self.events = events
        self.callbacks = callbacks
    }

    package var body: some View {
        if watcher.status == .current, let client = watcher.client, let events,
           !watcher.ticketPageProjects.isEmpty {
            SharedTicketsMounted(
                watcher: watcher,
                client: client,
                events: events,
                preference: preferences.preference(for: watcher.tab),
                callbacks: callbacks
            )
            .id(SharedMountKey(client: ObjectIdentifier(client), tab: watcher.tab))
        } else {
            unavailable
        }
    }

    @ViewBuilder private var unavailable: some View {
        switch watcher.status {
        case .current:
            if watcher.projects.isLoading {
                ProgressView("Loading projects…")
            } else if watcher.projects.value?.isEmpty == true {
                ContentUnavailableView("No projects", systemImage: "folder",
                    description: Text("Create a project or ask for access to one to see tickets."))
            } else {
                ContentUnavailableView {
                    Label("Couldn’t open \(watcher.tab.rawValue)", systemImage: "exclamationmark.circle")
                } description: {
                    Text("Check the connection and try loading your projects again.")
                } actions: {
                    Button("Retry", action: watcher.refresh)
                }
            }
        case .resynchronizing:
            ProgressView("Connecting…")
        default:
            let locked = watcher.status == .waitingForUnlock
            ContentUnavailableView {
                Label(locked ? callbacks.connectionLabel : "Offline. Displayed information may be out of date.",
                      systemImage: locked ? "lock.fill" : "wifi.slash")
            } description: {
                Text("Reconnect to continue working with tickets.")
            } actions: {
                Button("Reconnect", action: callbacks.reconnect)
            }
        }
    }
}

private struct SharedMountKey: Hashable {
    let client: ObjectIdentifier
    let tab: WatchTab
}

private struct SharedTicketsMounted: View {
    let watcher: WatchModel
    let client: ChecklistClient
    let events: DesktopEvents
    let preference: PagePreference
    @State private var host: TicketPageHost
    @State private var windowVisible = false
    @State private var renewal = UUID()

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
        _host = State(initialValue: TicketPageHost(
            client: client, watcher: watcher, callbacks: callbacks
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
        .background { TicketWindowVisibility { windowVisible = $0 } }
        .environment(\.pageWindowVisible, windowVisible)
        // A renewed watch can remain Connected throughout, with no status or project change.
        .onReceive(NotificationCenter.default.publisher(for: ChecklistClient.accessRenewed, object: client)
            .receive(on: RunLoop.main)) { _ in
            if preference.reason != nil { renewal = UUID() }
        }
        .task(id: recovery) { await recoverIfNeeded() }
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

    private func recoverIfNeeded() async {
        guard let recovery else { return }
        await preference.recoverTickets {
            guard await authorized(for: recovery.project),
                  windowVisible, watcher.status == .current, watcher.client === client,
                  watcher.selectedProject == recovery.project, !projects.isEmpty else { return false }
            return recovery.project == nil || watcher.project != nil
        }
    }

    private func authorized(for project: WatchID?) async -> Bool {
        if let project { return (try? await client.currentProjectScope(project.project)) != nil }
        return (try? await client.currentScope()) != nil
    }

    private struct Recovery: Equatable {
        let project: WatchID?
        let reason: String
        let renewal: UUID
    }

    private var recovery: Recovery? {
        guard windowVisible, let reason = preference.reason else { return nil }
        return Recovery(project: watcher.selectedProject, reason: reason, renewal: renewal)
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
        let point = TicketPanelPlacement.clamped(anchor: menu.intent.anchor, panelSize: CGSize(width: 200, height: 200), pageBounds: bounds)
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

private struct TicketWindowVisibility: NSViewRepresentable {
    let changed: (Bool) -> Void

    func makeNSView(context: Context) -> TicketWindowObserver {
        let view = TicketWindowObserver()
        view.changed = changed
        return view
    }

    func updateNSView(_ view: TicketWindowObserver, context: Context) { view.changed = changed }
}

/// Stays in the window even while the failed web view is gone.
private final class TicketWindowObserver: NSView {
    var changed: (Bool) -> Void = { _ in }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        let center = NotificationCenter.default
        center.removeObserver(self, name: NSWindow.didChangeOcclusionStateNotification, object: nil)
        if let window {
            center.addObserver(self, selector: #selector(updateVisibility),
                               name: NSWindow.didChangeOcclusionStateNotification, object: window)
        }
        updateVisibility()
    }

    @objc private func updateVisibility() {
        // AppKit can attach the view during a SwiftUI update.
        Task { @MainActor [weak self] in
            guard let self else { return }
            changed(window?.occlusionState.contains(.visible) == true)
        }
    }
}
