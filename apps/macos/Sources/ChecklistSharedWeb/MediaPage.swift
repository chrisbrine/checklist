import ChecklistMedia
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI
import WebKit

@MainActor @Observable
package final class PagePreference {
    private let defaults: UserDefaults
    private let key: String
    let place = KeptPlace()
    var shared: Bool {
        didSet {
            reason = nil
            place.forget()
            defaults.set(shared, forKey: key)
        }
    }
    private(set) var reason: String?

    package init(window: UUID?, defaults: UserDefaults, page: String = "media") {
        self.defaults = defaults
        key = "workspace.page.\(page).\(window?.uuidString ?? "primary").shared"
        shared = defaults.bool(forKey: key)
    }

    /// The owner leaves Media review or asks for one take. The next visit then opens the first round that waits.
    package func leave() { place.forget() }

    func fallback(_ failure: DesktopFailure) {
        shared = false
        reason = failure.rawValue + " You’re back on the native page."
    }
}

package struct PageSwitch: View {
    @Bindable var preference: PagePreference
    package init(preference: PagePreference) { self.preference = preference }

    package var body: some View {
        Picker("Media review page", selection: $preference.shared) {
            Text("Shared").tag(true)
            Text("Native").tag(false)
        }
        .labelsHidden()
        .pickerStyle(.segmented)
        .fixedSize()
        .accessibilityLabel("Media review page")
        .accessibilityValue(preference.shared ? "Shared, native decisions" : "Native")
        .help("Use the Mac controls below the shared page to decide.")
    }
}

@MainActor @Observable
package final class PageCommands {
    weak var page: WKWebView?
    var finding = false
    var query = ""
    package func find() { finding = true }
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

package struct MediaPage: View {
    let watcher: WatchModel
    let client: ChecklistClient
    let configuration: ProjectMediaConfiguration
    let preference: PagePreference?
    let events: DesktopEvents?
    let openTicket: (WatchID) -> Void
    let native: MediaWorkspace
    @Environment(\.mediaReviewLink) private var link
    @Environment(\.webPackage) private var web
    @State private var selection: MediaReviewLink?
    @State private var nativeTake: String?
    @State private var roundType: String?
    @State private var strip = StripSession()
    @State private var commands = PageCommands()
    @State private var sheet: MediaSheet?
    @FocusState private var findFocus: Bool

    package init(watcher: WatchModel, configuration: ProjectMediaConfiguration,
                 host: (ChecklistClient, PagePreference?, DesktopEvents?), openTicket: @escaping (WatchID) -> Void,
                 native: () -> MediaWorkspace) {
        self.watcher = watcher
        self.configuration = configuration
        (client, preference, events) = host
        self.openTicket = openTicket
        self.native = native()
    }

    private var shared: Bool { preference?.shared == true && events != nil && watcher.project != nil }

    package var body: some View {
        VStack(spacing: 0) {
            if let reason = preference?.reason {
                Text(reason).foregroundStyle(.secondary).padding(8).accessibilityAddTraits(.isStaticText)
            }
            // Preserve the existing SwiftUI identity, desk, drafts and in-flight work.
            // A collapsed native viewport cannot credit playback under the shared page.
            native.environment(\.mediaReviewLink, selection ?? link)
                .onPreferenceChange(CurrentMediaTake.self) { nativeTake = $0 }
                .frame(width: shared ? 0 : nil, height: shared ? 0 : nil)
                .clipped().opacity(shared ? 0 : 1)
                .disabled(shared).accessibilityHidden(shared).allowsHitTesting(!shared)
            if shared, let preference, let events, let row = watcher.project {
                sharedView(row, preference: preference, events: events).id(row.id.project.opaqueID)
            }
        }
        .onChange(of: link) { _, value in selection = value }
    }

    private func dismissSheet() { sheet = nil }
    private func showTicket(_ id: WatchID) { sheet = nil; openTicket(id) }

    private var findBar: some View {
        HStack {
            TextField("Find on page", text: $commands.query)
                .focused($findFocus).onSubmit(commands.next).onAppear { findFocus = true }
            Button("Next", action: commands.next)
            Button("Done") { commands.finding = false }.keyboardShortcut(.cancelAction)
        }.padding(6)
    }

    private func reviewTypePicker(_ id: String) -> some View {
        Picker("Review type", selection: Binding(get: { id }, set: { roundType = $0 })) {
            ForEach(configuration.roundTypes, id: \.id) { Text($0.title).tag($0.id) }
        }.padding()
    }

    @ViewBuilder private func newRound(project: String) -> some View {
        let types = configuration.roundTypes
        let current = types.first { $0.id == roundType } ?? types.first
        VStack {
            if let current {
                reviewTypePicker(current.id)
                configuration.newRound(current.id, project: project, client: client) { sheet = nil; watcher.refresh() }
                    .id(current.id)
            } else {
                Text("No review types are available.")
                Button("Done", action: dismissSheet)
            }
        }
    }

    private func sharedView(_ row: WatchRow, preference: PagePreference, events: DesktopEvents) -> some View {
        VStack {
            if commands.finding { findBar }
            EmbeddedMedia(web: web, project: .init(id: row.id.project, name: row.title), client: client,
                          events: events, commands: commands, strip: strip, place: preference.place, selection: nativeTake ?? (selection ?? link)?.take ?? "",
                          select: { selection = MediaReviewLink(take: $0, round: $1) },
                          present: { if sheet == nil { sheet = $0 } },
                          native: { preference.shared = false }, failed: { preference.fallback($0) })
            DecisionStrip(session: strip).fixedSize(horizontal: false, vertical: true)
        }
        .focusedSceneValue(\.sharedPage, commands)
        .sheet(item: $sheet) { choice in
            switch choice {
            case .reviewTypes:
                VStack {
                    MediaProjectSettings(project: row.id.project, client: client, writable: row.value["archived"].bool != true,
                                         openTicket: showTicket, changed: watcher.refresh)
                    Button("Done", action: dismissSheet).keyboardShortcut(.cancelAction)
                }.padding().frame(width: 640, height: 500)
            case .newRound: newRound(project: row.id.project)
            case .round(let action, let round, let item):
                DesktopRoundForm(workspace: native, option: action, round: round, item: item, result: strip.card?.selection.result) {
                    sheet = nil
                    watcher.refresh()
                    commands.refresh()
                }
            case .inspect(let targets): DesktopInspection(targets: targets, client: client, done: dismissSheet)
            }
        }
    }
}

private struct EmbeddedMedia: NSViewRepresentable {
    let web: WebPackage
    let project: DesktopProject
    let client: ChecklistClient
    let events: DesktopEvents
    let commands: PageCommands
    let strip: StripSession
    let place: KeptPlace
    let selection: String
    let select: (String, String?) -> Void
    let present: (MediaSheet) -> Void
    let native: () -> Void
    let failed: (DesktopFailure) -> Void
    @AppStorage("checklist.textScale") private var scale = 1.0
    @Environment(\.colorScheme) private var scheme

    func makeCoordinator() -> DesktopHost {
        let bundle = WebBundle(root: web.root)
        let assets = NativeAssets(client: client, project: project.id, view: UUID().uuidString)
        let host = DesktopHost(bundle: bundle, project: project, selection: selection, fetch: { query in
            let response = try await client.read(query)
            return (response.body, response.etag)
        }, load: assets.load)
        host.onFailure = { reason in Task { @MainActor in failed(reason) } }
        host.place = place.note(project: project.id, client: client)
        host.keep = { [project, client, place] in place.keep($0, project: project.id, client: client) }
        host.showNative = native
        host.select = select
        host.sheet = { [weak strip] choice in
            if case .inspect(let originals) = choice, strip?.inspect(originals) == true { return }
            present(choice)
        }
        strip.present = present
        host.strip = strip
        host.proposal = { [weak strip] in strip?.propose($0, client: client) }
        host.connect(events, client: client)
        return host
    }

    func makeNSView(context: Context) -> NSView {
        guard let page = context.coordinator.start(pin: web.digest) else { return NSView() }
        commands.page = page
        strip.page = page
        return page
    }

    func updateNSView(_ view: NSView, context: Context) {
        guard let page = view as? WKWebView else { return }
        page.pageZoom = scale
        page.appearance = NSAppearance(named: scheme == .dark ? .darkAqua : .aqua)
    }

    static func dismantleNSView(_ view: NSView, coordinator: DesktopHost) { coordinator.close() }
}
