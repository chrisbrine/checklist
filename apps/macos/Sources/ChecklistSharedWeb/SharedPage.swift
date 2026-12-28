import ChecklistTransport
import SwiftUI
import WebKit

@MainActor @Observable
package final class PagePreference {
    private let defaults: UserDefaults
    private let key: String
    private let keepsPlaceOnSwitch: Bool
    @ObservationIgnored private var priorProjects = Set<PageID>()
    let place = KeptPlace()
    package var shared: Bool {
        didSet {
            reason = nil
            if !keepsPlaceOnSwitch { place.forget() }
            defaults.set(shared, forKey: key)
        }
    }
    package private(set) var reason: String?

    package init(window: UUID?, defaults: UserDefaults, page: String = "media", keepsPlaceOnSwitch: Bool = false) {
        self.defaults = defaults
        self.keepsPlaceOnSwitch = keepsPlaceOnSwitch
        key = "workspace.page.\(page).\(window?.uuidString ?? "primary").shared"
        shared = defaults.bool(forKey: key)
    }

    /// A grant can end while the native page is shown, with no active host to clear its note.
    func checkPlaceScope(_ projects: [PageProject]) {
        guard keepsPlaceOnSwitch else { return }
        let current = Set(projects.map { PageID($0.id) })
        if !priorProjects.isSubset(of: current) { place.forget() }
        priorProjects = current
    }

    package func leave() {
        place.forget()
        priorProjects = []
    }

    func fallback(_ failure: DesktopFailure) {
        leave()
        shared = false
        reason = failure.rawValue + " You’re back on the native page."
    }
}

package struct PageSwitch: View {
    @Bindable var preference: PagePreference
    private let label: String

    package init(preference: PagePreference, page: String = "Media review") {
        self.preference = preference
        label = page + " page"
    }

    package var body: some View {
        Picker(label, selection: $preference.shared) {
            Text("Shared").tag(true)
            Text("Native").tag(false)
        }
        .labelsHidden()
        .pickerStyle(.segmented)
        .fixedSize()
        .accessibilityLabel(label)
        .accessibilityValue(preference.shared ? "Shared, native decisions" : "Native")
        .help("Use the Mac controls below the shared page to decide.")
    }
}

@MainActor @Observable
package final class PageCommands {
    /// What the app may ask of a page, and the draft that it tells. None of them decides anything.
    package enum Call: String { case refresh, move, select, find, back, draft, showField = "show_field" }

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

    package func back() { page?.evaluateJavaScript("document.getElementById('back').click()") }
    package func refresh() { page?.evaluateJavaScript("document.getElementById('refresh').click()") }
    func next() { page?.find(query, configuration: WKFindConfiguration()) { _ in } }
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
}

/// The web view of one registered page. Only the app opens one, because it holds the client.
package struct SharedPage: NSViewRepresentable {
    @MainActor package final class Coordinator { var host: DesktopHost? }

    let name: String
    let registry: PageRegistry
    let projects: [PageProject]
    let client: ChecklistClient
    let events: DesktopEvents
    let preference: PagePreference
    let commands: PageCommands
    @AppStorage("checklist.textScale") private var scale = 1.0

    /// `projects`: what the window shows now. A change of it reaches the open page.
    package init(_ name: String, in registry: PageRegistry, projects: [PageProject],
                 host: (ChecklistClient, DesktopEvents), window: (PagePreference, PageCommands)) {
        (self.name, self.registry, self.projects) = (name, registry, projects)
        ((client, events), (preference, commands)) = (host, window)
    }

    package func makeCoordinator() -> Coordinator { .init() }

    package func makeNSView(context: Context) -> NSView {
        let web = context.environment.webPackage
        guard let make = registry.page(name) else {
            Task { preference.fallback(.handshake) }
            return NSView()
        }
        let host = DesktopHost(bundle: WebBundle(root: web.root), source: source, make: make)
        context.coordinator.host = host
        // Media review keeps its place for one project. A page of several has one place for the window.
        let owner = projects.count == 1 ? projects[0].id : ""
        preference.checkPlaceScope(projects)
        host.onFailure = { [preference] reason in Task { @MainActor in preference.fallback(reason) } }
        host.place = preference.place.note(project: owner, client: client)
        host.keep = { [client, preference] in preference.place.keep($0, project: owner, client: client) }
        host.showNative = { [preference] in preference.shared = false }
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

    package func updateNSView(_ view: NSView, context: Context) {
        preference.checkPlaceScope(projects)
        context.coordinator.host?.follow(projects)
        guard let page = view as? WKWebView else { return }
        page.pageZoom = scale
        page.appearance = NSAppearance(named: context.environment.colorScheme == .dark ? .darkAqua : .aqua)
    }

    package static func dismantleNSView(_ view: NSView, coordinator: Coordinator) { coordinator.host?.close() }
}
