import ChecklistEvidence
import ChecklistPageBrowser
import ChecklistTransport
import SwiftUI
import WebKit

enum DesktopFailure: String, Error {
    case assets = "The shared page is missing or has changed."
    case timeout = "The shared page took too long to open."
    case handshake = "The shared page couldn’t start."
    case terminated = "The shared page stopped responding."
    case revoked = "Access to this project changed."
    case scope = "The shared page can’t show this many projects."
    case projects = "The projects in this window changed."
}

@MainActor @Observable
package final class PagePreference {
    @ObservationIgnored private var priorProjects = Set<PageID>()
    let place = KeptPlace()
    private var failure: DesktopFailure?
    @ObservationIgnored private var automaticRetries: [ContinuousClock.Instant] = []
    package var reason: String? { failure?.rawValue }

    /// Discard a previous version's screen choice, including an automatic fallback after a fault.
    package init(window: UUID?, defaults: UserDefaults, page: String = "media") {
        let key = "workspace.page.\(page).\(window?.uuidString ?? "primary").shared"
        if defaults.object(forKey: key) != nil { defaults.removeObject(forKey: key) }
    }

    func checkPlaceScope(_ projects: [PageProject]) {
        let current = Set(projects.map { PageID($0.id) })
        if !priorProjects.isSubset(of: current) { place.forget() }
        priorProjects = current
    }

    package func leave() { place.forget(); priorProjects = []; failure = nil }
    func fallback(_ failure: DesktopFailure) { leave(); self.failure = failure }
    package func retry() { failure = nil }

    // Keep the budget across remounts, including a page that opens and immediately dies again.
    func ticketRetryDelay(at now: ContinuousClock.Instant) -> Duration? {
        guard failure == .timeout else { return nil }
        automaticRetries.removeAll { now - $0 >= .seconds(60) }
        switch automaticRetries.count {
        case 0: return .seconds(1)
        case 1: return .seconds(3)
        default: return nil
        }
    }

    package func recoverTickets(authorized: @MainActor () async -> Bool) async {
        guard let failure, let delay = ticketRetryDelay(at: .now) else { return }
        do { try await Task.sleep(for: delay) } catch { return }
        guard !Task.isCancelled, await authorized(), !Task.isCancelled, self.failure == failure else { return }
        automaticRetries.append(.now)
        retry()
    }
}

struct PageRecovery<Content: View>: View {
    let preference: PagePreference
    @ViewBuilder let content: () -> Content

    var body: some View {
        if let reason = preference.reason {
            ContentUnavailableView {
                Label("Page unavailable", systemImage: "exclamationmark.triangle")
            } description: {
                Text(reason)
            } actions: {
                Button("Retry", action: preference.retry)
            }
        } else {
            content()
        }
    }
}

extension FocusedValues {
    @Entry package var sharedPage: PageCommands?
}

/// The shared page that this app carries, with the digest that the app was built with.
struct WebPackage {
    let root: URL
    let digest: String

    static var installed: Self {
        .init(root: Bundle.main.bundleURL.appending(path: "Contents/Resources/WebApp"),
              digest: Bundle.main.object(forInfoDictionaryKey: "ChecklistWebManifestSHA256") as? String ?? "")
    }
}

extension EnvironmentValues {
    @Entry var webPackage = WebPackage.installed
    @Entry package var pageWindowVisible = true
    @Entry package var pageActive = true
    @Entry package var pageWebStore: SharedPage.WebStore?
}

/// The web view of one registered page. Only the app opens one, because it holds the client.
package struct SharedPage: View {
    let name: String
    let registry: PageRegistry
    let projects: [PageProject]
    let client: ChecklistClient
    let events: DesktopEvents
    let preference: PagePreference
    let commands: PageCommands
    @State private var observedVisible = false

    /// `projects`: what the window shows now. A change of it reaches the open page.
    package init(_ name: String, in registry: PageRegistry, projects: [PageProject],
                 host: (ChecklistClient, DesktopEvents), window: (PagePreference, PageCommands)) {
        (self.name, self.registry, self.projects) = (name, registry, projects)
        ((client, events), (preference, commands)) = (host, window)
    }

    package var body: some View {
        PageRecovery(preference: preference) {
            VStack(spacing: 0) {
                if commands.finding { PageFindBar(commands: commands) }
                MountedPage(name: name, registry: registry, projects: projects, client: client,
                            events: events, preference: preference, commands: commands, observedVisible: observedVisible)
            }
        }
        .background { WindowVisibility { observedVisible = $0 } }
    }
}

private struct MountedPage: NSViewRepresentable {
    @MainActor final class Coordinator {
        var host: DesktopHost?
        var loadTask: Task<Void, Never>?
        weak var commands: PageCommands?
        weak var page: MediaBrowser?
        var active = true
        var pageActive = true
        var scheme: ColorScheme = .light
        var scale = 1.0

        func report(_ failure: DesktopFailure, to preference: PagePreference, commands: PageCommands) {
            Task { @MainActor [weak self] in
                guard self?.active == true else { return }
                if let mounted = self?.page { commands.disconnected(from: mounted) }
                preference.fallback(failure)
            }
        }
    }

    let name: String
    let registry: PageRegistry
    let projects: [PageProject]
    let client: ChecklistClient
    let events: DesktopEvents
    let preference: PagePreference
    let commands: PageCommands
    let observedVisible: Bool
    @AppStorage("checklist.textScale") private var scale = 1.0

    func makeCoordinator() -> Coordinator { .init() }

    func makeNSView(context: Context) -> PageContainerView {
        let container = PageContainerView(), web = context.environment.webPackage
        context.coordinator.commands = commands
        guard let make = registry.page(name) else {
            context.coordinator.report(.handshake, to: preference, commands: commands)
            return container
        }
        let cached = WebBundleStore.cached(root: web.root, pin: web.digest)
        let host = DesktopHost(bundle: cached.map(WebBundle.init(snapshot:)) ?? WebBundle(lazyRoot: web.root), source: source, make: make)
        context.coordinator.host = host
        let pageActive = context.environment.pageActive
        context.coordinator.pageActive = pageActive
        context.coordinator.scheme = context.environment.colorScheme
        context.coordinator.scale = scale
        host.windowVisible = observedVisible && context.environment.pageWindowVisible && pageActive
        let owner = projects.count == 1 ? projects[0].id : ""
        preference.checkPlaceScope(projects)
        host.onFailure = { [weak coordinator = context.coordinator, preference, commands] reason in
            coordinator?.report(reason, to: preference, commands: commands)
        }
        host.place = preference.place.note(project: owner, client: client)
        host.keep = { [client, preference] in preference.place.keep($0, project: owner, client: client) }
        host.onOpen = { [commands] in commands.opened() }
        host.connect(events, client: client)
        let store = context.environment.pageWebStore?.store(for: client) ?? .nonPersistent()
        if let cached {
            mount(cached, on: host, in: container, coordinator: context.coordinator, store: store)
        } else {
            context.coordinator.loadTask = Task { @MainActor [weak coordinator = context.coordinator, weak container] in
                let snapshot = await WebBundleStore.verify(root: web.root, pin: web.digest)
                guard !Task.isCancelled, let coordinator, coordinator.active, let container, !host.closed else { return }
                guard let snapshot else { host.fail(.assets); return }
                mount(snapshot, on: host, in: container, coordinator: coordinator, store: store)
            }
        }
        return container
    }

    private func mount(_ snapshot: WebBundle.Snapshot, on host: DesktopHost, in container: PageContainerView,
                       coordinator: Coordinator, store: WKWebsiteDataStore) {
        guard let page = host.start(verified: snapshot, dataStore: store) else { return }
        page.pageZoom = coordinator.scale
        page.appearance = NSAppearance(named: coordinator.scheme == .dark ? .darkAqua : .aqua)
        coordinator.page = page
        commands.page = page
        container.attach(page, active: coordinator.pageActive)
    }

    private var source: PageSource {
        let view = UUID().uuidString
        return PageSource(fetch: { [client] query in
            let response = try await client.read(query)
            return (response.body, response.etag)
        }, text: { [client] in try await client.readPlainText($0) }, load: { [client] key, size in
            try await NativeAssets(client: client, project: key.project.rawValue, view: view).load(key, size: size)
        })
    }

    func updateNSView(_ view: PageContainerView, context: Context) {
        preference.checkPlaceScope(projects)
        let pageActive = context.environment.pageActive
        context.coordinator.pageActive = pageActive
        context.coordinator.scheme = context.environment.colorScheme
        context.coordinator.scale = scale
        if let host = context.coordinator.host {
            host.windowVisible = observedVisible && context.environment.pageWindowVisible && pageActive
            host.follow(projects)
            view.setActive(pageActive, ready: host.ready)
            if let page = view.page {
                page.setAccessibilityLabel(host.surface.title)
                page.pageZoom = scale
                page.appearance = NSAppearance(named: context.environment.colorScheme == .dark ? .darkAqua : .aqua)
            }
        }
    }

    static func dismantleNSView(_ view: PageContainerView, coordinator: Coordinator) {
        let mounted = coordinator.page
        coordinator.active = false
        coordinator.loadTask?.cancel()
        coordinator.loadTask = nil
        view.detach()
        coordinator.host?.close()
        if let mounted { coordinator.commands?.disconnected(from: mounted) }
    }
}
