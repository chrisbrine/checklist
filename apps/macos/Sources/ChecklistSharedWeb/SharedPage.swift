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
    /// One of the first answers is about something else than the page asked for, or has another shape.
    case mismatch = "Checklist sent an answer that this page can’t use."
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

    package func leave() {
        place.forget()
        priorProjects = []
        failure = nil
    }

    func fallback(_ failure: DesktopFailure) {
        leave()
        self.failure = failure
    }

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

@MainActor @Observable
package final class PageCommands {
    /// What the app may ask of a page, and the draft that it tells. None of them decides anything.
    package enum Call: String {
        case refresh, move, select, find, back, draft, showField = "show_field"
        /// The owner goes into the page with it, also out of a note, so the page gets the keyboard.
        var leads: Bool { [.move, .find, .back, .showField].contains(self) }
    }

    weak var page: WKWebView? { didSet { isOpen = false } }
    @ObservationIgnored private var isOpen = false
    @ObservationIgnored private(set) var waiting: [(call: Call, json: String)] = []
    package var window: NSWindow? { page?.window }
    var finding = false
    var query = ""
    private let hasSearch: Bool

    /// `hasSearch`: ⌘F goes to the search field of the page. Else a bar searches the text on the screen.
    package init(hasSearch: Bool = false) { self.hasSearch = hasSearch }

    package func find() { if hasSearch { ask(.find) } else { finding = true } }

    /// `json`: the one argument. A page that is still opening gets the call when it stands on the screen: a script that comes
    /// earlier runs in the empty document before the page and is lost with it.
    package func ask(_ call: Call, _ json: String = "null") {
        guard isOpen, let page else { return waiting.append((call, json)) }
        if call.leads { page.window?.makeFirstResponder(page) }
        page.callAsyncJavaScript("globalThis.__checklistPage?.[name]?.(JSON.parse(json))", arguments: ["name": call.rawValue, "json": json],
                                 in: nil, in: .page, completionHandler: nil)
    }

    /// The page shows its first content and follows the live changes.
    func opened() {
        isOpen = true
        let calls = waiting
        waiting = []
        calls.forEach { ask($0.call, $0.json) }
    }

    func disconnected() {
        page = nil
        waiting.removeAll()
        finding = false
    }

    package func back() {
        window?.makeFirstResponder(page)
        page?.evaluateJavaScript("document.getElementById('back').click()")
    }
    package func refresh() { page?.evaluateJavaScript("document.getElementById('refresh').click()") }
    func next() { page?.find(query, configuration: WKFindConfiguration()) { _ in } }
}

extension FocusedValues {
    @Entry package var sharedPage: PageCommands?
}

private struct PageFindBar: View {
    @Bindable var commands: PageCommands
    @FocusState private var findFocus: Bool

    var body: some View {
        HStack {
            TextField("Find on page", text: $commands.query)
                .focused($findFocus).onSubmit(commands.next).onAppear { findFocus = true }
            Button("Next", action: commands.next)
            Button("Done") { commands.finding = false }.keyboardShortcut(.cancelAction)
        }.padding(6)
    }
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
                            events: events, preference: preference, commands: commands)
            }
        }
    }
}

private struct MountedPage: NSViewRepresentable {
    @MainActor final class Coordinator {
        var host: DesktopHost?
        var active = true

        func report(_ failure: DesktopFailure, to preference: PagePreference, commands: PageCommands) {
            // Starting a view may fail synchronously. Publish after SwiftUI finishes mounting it.
            Task { @MainActor [weak self] in
                guard self?.active == true else { return }
                commands.disconnected()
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
    @AppStorage("checklist.textScale") private var scale = 1.0

    func makeCoordinator() -> Coordinator { .init() }

    func makeNSView(context: Context) -> NSView {
        let web = context.environment.webPackage
        guard let make = registry.page(name) else {
            context.coordinator.report(.handshake, to: preference, commands: commands)
            return NSView()
        }
        let host = DesktopHost(bundle: WebBundle(root: web.root), source: source, make: make)
        context.coordinator.host = host
        host.windowVisible = context.environment.pageWindowVisible
        // Media review keeps its place for one project. A page of several has one place for the window.
        let owner = projects.count == 1 ? projects[0].id : ""
        preference.checkPlaceScope(projects)
        host.onFailure = { [weak coordinator = context.coordinator, preference, commands] reason in
            coordinator?.report(reason, to: preference, commands: commands)
        }
        host.place = preference.place.note(project: owner, client: client)
        host.keep = { [client, preference] in preference.place.keep($0, project: owner, client: client) }
        host.onOpen = { [commands] in commands.opened() }
        host.connect(events, client: client)
        guard let page = host.start(pin: web.digest) else { return NSView() }
        commands.page = page
        return page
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

    func updateNSView(_ view: NSView, context: Context) {
        preference.checkPlaceScope(projects)
        context.coordinator.host?.windowVisible = context.environment.pageWindowVisible
        context.coordinator.host?.follow(projects)
        guard let page = view as? WKWebView else { return }
        page.pageZoom = scale
        page.appearance = NSAppearance(named: context.environment.colorScheme == .dark ? .darkAqua : .aqua)
    }

    static func dismantleNSView(_ view: NSView, coordinator: Coordinator) {
        coordinator.active = false
        coordinator.host?.close()
    }
}
