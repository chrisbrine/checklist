import ChecklistTestFixtures
import ChecklistTestViews
import SwiftUI
import WebKit
import XCTest
@testable import ChecklistApp
@testable import ChecklistSharedWeb
@testable import ChecklistTransport
@testable import ChecklistWatchCore

final class SharedPageWindowTests: XCTestCase {
    func builtPage() throws -> WebBundle {
        try WebBundle(root: packagedPage())
    }
}

/// The Media review tab of the app's own window scene, with the real connection, in a window outside every screen.
@MainActor
final class ReviewWindow {
    let runtime = ChecklistRuntime()
    let state: WorkspaceWindowState
    let client: ChecklistClient
    let window: MovieWindow

    struct Surface: View {
        @Bindable var state: WorkspaceWindowState
        var body: some View {
            if state.watcher.available {
                ProjectWorkspace(watcher: state.watcher, connectionLabel: "", mediaProject: $state.mediaProject) { _ in }
                    .environment(\.mediaReviewLink, state.mediaLink)
            }
        }
    }

    init<Content: View>(_ client: ChecklistClient, preferences: UserDefaults, package: WebPackage, size: CGSize,
                        @ViewBuilder content: @escaping (WorkspaceWindowState, ChecklistRuntime) -> Content) throws {
        self.client = client
        window = MovieWindow(contentRect: CGRect(origin: .zero, size: size), styleMask: .borderless, backing: .buffered, defer: false)
        let registry = WorkspaceWindowRegistry(defaults: preferences)
        state = registry.primary
        let routes = WorkspaceRoutes(
            state: state, desktopEvents: runtime.connection.desktopEvents,
            openStorage: { [weak runtime] in runtime?.open($0) },
            reconnect: { [weak runtime] in runtime?.reconnect() }
        )
        let scene = WorkspaceWindowScene(registry: registry, windowID: nil) { [runtime] in content($0, runtime) }
        let host = NSHostingView(rootView: scene.environment(\.workspaceRoutes, routes).environment(\.webPackage, package))
        host.sizingOptions = []
        try window.host(host)
        runtime.connection.client = client
        runtime.connection.watcher = state.watcher
        runtime.connection.startWatching(client)
    }

    func close() {
        runtime.connection.watchTask?.cancel()
        window.orderOut(nil)
        window.contentView = nil
        window.close()
    }

    var page: WKWebView? {
        var next = [window.contentView].compactMap { $0 }
        while let view = next.popLast() {
            if let page = view as? WKWebView { return page }
            next += view.subviews
        }
        return nil
    }

    var note: String { state.sharedMedia.place.note(project: "p", client: client) }

    func wait(_ what: String, line: UInt = #line, until done: () async throws -> Bool) async throws {
        let end = ContinuousClock.now + .seconds(15)
        while try await !done() {
            guard ContinuousClock.now < end else {
                let text = try? await page?.evaluateJavaScript("document.querySelector('#main')?.innerText.slice(0, 600)")
                XCTFail("Timed out waiting for \(what). The page shows \(text ?? "nothing")", line: line)
                throw CancellationError()
            }
            try await Task.sleep(for: .milliseconds(40))
        }
    }

    func opens(_ round: String, line: UInt = #line) async throws -> WKWebView {
        try await wait("the round \(round)", line: line) { try await holds("document.querySelector('#main-heading').textContent === '\(round)' && document.querySelector('.card')") }
        return try XCTUnwrap(page, line: line)
    }

    /// A page that just begins to load refuses scripts. That is no answer yet.
    func holds(_ script: String) async throws -> Bool { (try? await page?.evaluateJavaScript("Boolean(\(script))")) as? Bool == true }
    func run(_ script: String) async throws { _ = try await page?.evaluateJavaScript(script + "; true") }

    /// Every picture on the screen gave its card the final height.
    func settles(line: UInt = #line) async throws {
        try await wait("the pictures", line: line) {
            try await holds("""
                [...document.querySelectorAll(".card .take-stage")].every(stage => {
                  const {top, bottom, height} = stage.getBoundingClientRect();
                  return Math.min(bottom, innerHeight) - Math.max(top, 0) < height / 4 ||
                    [...stage.querySelectorAll("img")].every(image => image.naturalWidth > 1);
                })
                """)
        }
        try await Task.sleep(for: .milliseconds(250))
    }
}

/// What the owner sees of a round.
private struct Sight: Equatable {
    let words: [String]
    let places: [String: Double]

    @MainActor init(_ window: ReviewWindow) async throws {
        let read = try await window.page?.evaluateJavaScript("""
            (() => {
              const texts = where => [...document.querySelectorAll(where)].map(node => node.textContent).join("; ");
              const shown = [...document.querySelectorAll(".card")].filter(card => { const box = card.getBoundingClientRect(); return box.bottom > 160 && box.top < innerHeight; });
              return [["#main-heading", ".pill[aria-pressed=true]", ".card[aria-current=true] h2", ".notice"].map(texts),
                Object.fromEntries(shown.map(card => [card.dataset.item, card.getBoundingClientRect().top]))];
            })()
            """) as? [Any]
        words = try XCTUnwrap(read?.first as? [String])
        places = try XCTUnwrap(read?.last as? [String: Double])
    }

    func assertStands(_ other: Self, line: UInt = #line) {
        XCTAssertEqual(words, other.words, line: line)
        XCTAssertEqual(Set(places.keys), Set(other.places.keys), line: line)
        for (item, place) in places { XCTAssertEqual(place, other.places[item] ?? .infinity, accuracy: 1.5, item, line: line) }
    }
}

/// CL-896: the app closes the shared page while the connection is down and builds another one afterwards.
extension SharedPageWindowTests {
    /// A paired client in a window of the app that shows `content`. Everything is gone afterwards.
    @MainActor
    func paired<Content: View>(_ route: @escaping OwnerFixture.Route, package: WebPackage, size: CGSize,
                               @ViewBuilder content: @escaping (WorkspaceWindowState, ChecklistRuntime) -> Content,
                               _ test: (ReviewWindow, OwnerFixture) async throws -> Void) async throws {
        let name = "desktop-window-\(UUID())", preferences = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { preferences.removePersistentDomain(forName: name) }
        let fixture = try OwnerFixture(route: route)
        defer { fixture.server.close() }
        _ = try await fixture.client.probe()
        fixture.device.permit(200)
        try await fixture.client.pair(approvalID: fixture.service.approval, code: fixture.service.code, confirmedServerID: fixture.service.serverID)
        let window = try ReviewWindow(fixture.client, preferences: preferences, package: package, size: size, content: content)
        defer { window.close() }
        try await window.wait("the connection") { window.state.watcher.status == .current }
        try await test(window, fixture)
        await fixture.client.close()
    }

    @MainActor
    func review(_ network: ReconnectNetwork, size: CGSize = CGSize(width: 1100, height: 900), refuseFirstReconnect: Bool = false,
                _ test: (ReviewWindow, OwnerFixture) async throws -> Void) async throws {
        let bundle = try builtPage()
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let pin = try String(contentsOf: root.appending(path: "Bundle/WebApp.sha256"), encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)
        let package = WebPackage(root: bundle.root, digest: pin)
        let attempts = Record<Void>()
        let route: OwnerFixture.Route = { request, reply, service in
            if refuseFirstReconnect, request.path == "/v1/events", attempts.add(()) == 2 {
                reply.json(401, ["error": ["code": "UNAUTHORIZED"]])
                return true
            }
            return network.respond(request, reply, service)
        }
        try await paired(route, package: package, size: size, content: { state, _ in ReviewWindow.Surface(state: state) }) { window, fixture in
            window.state.watcher.selectProject(WatchID("p", "p"))
            if network.historyOnly { window.state.openRetainedRound(project: "p", round: "looks") }
            else { window.state.mediaProject = "p".opaqueID }
            try await test(window, fixture)
            XCTAssertNil(window.state.sharedMedia.reason, "The shared page failed")
            let commands = fixture.server.requests.map(\.path).filter { $0.hasPrefix("/v1/commands/") }
            XCTAssertEqual(Set(commands).subtracting(["/v1/commands/media_original_read"]), [], "A page that comes back decides nothing")
        }
    }

    @MainActor
    func testRetainedRoundOpensWithNoEnabledTypesAndNoOldPageChoice() async throws {
        try await review(ReconnectNetwork(historyOnly: true)) { window, _ in
            _ = try await window.opens("Looks")
            let retired = try await window.holds("!window.__checklistHost.capabilities.includes('native_page')")
            XCTAssertTrue(retired)
            XCTAssertEqual(window.state.mediaLink?.round, "looks")
        }
    }

    @MainActor
    func testEventStream401ReloadsProjectsAndReopensSharedMedia() async throws {
        let network = try ReconnectNetwork()
        try await review(network, refuseFirstReconnect: true) { window, fixture in
            let before = try await window.opens("Newer")
            let watcher = window.state.watcher
            XCTAssertEqual(watcher.projects.value?.map(\.id.id), ["p"])
            try XCTUnwrap(network.streams.values.last).drop()
            await fixture.client.wakeReconnect()
            try await window.wait("the refreshed stream") { network.streams.values.count == 2 && watcher.status == .current }
            XCTAssertEqual(fixture.service.refreshCount, 1)
            let paths = fixture.server.requests.map(\.path)
            let refresh = try XCTUnwrap(paths.lastIndex(of: "/v1/auth/token/refresh"))
            XCTAssertTrue(paths.suffix(from: refresh).contains("/v1/projects"))
            XCTAssertEqual(try XCTUnwrap(watcher.projects.value).map(\.id.id), ["p"])
            let after = try await window.opens("Newer")
            XCTAssertFalse(before === after)
            XCTAssertEqual(watcher.project?.id.id, "p")
        }
    }

    /// Breaks the event stream, and lets no new connection through before `meanwhile` ends.
    @MainActor
    func drop(_ window: ReviewWindow, _ network: ReconnectNetwork, _ fixture: OwnerFixture, meanwhile: () -> Void = {}) async throws {
        let before = try XCTUnwrap(window.page)
        fixture.server.cutHandshakes(true)
        try XCTUnwrap(network.streams.values.last).drop()
        try await window.wait("the drop") { window.state.watcher.status != .current && window.page == nil }
        XCTAssertTrue(before.isHidden)
        meanwhile()
        fixture.server.cutHandshakes(false)
        await fixture.client.wakeReconnect()
        try await window.wait("a new page") { window.state.watcher.status == .current && window.page != nil }
        XCTAssertFalse(window.page === before)
    }

    @MainActor
    func openLooks(_ window: ReviewWindow) async throws {
        _ = try await window.opens("Newer")
        try await window.run("document.querySelector('[data-key=\"round:choose\"]').click()")
        try await window.wait("the round list") { try await window.holds("document.querySelector('.pop.rounds [data-key=\"round:looks\"]')") }
        try await window.run("document.querySelector('.pop.rounds [data-key=\"round:looks\"]').click()")
        _ = try await window.opens("Looks")
        try await window.run("document.querySelector('[data-key=\"filter:pending\"]').click()")
    }

    /// Opens the older round, shows what waits and scrolls to an item of the second page, away from the chosen one.
    @MainActor
    private func openOlderRound(_ window: ReviewWindow) async throws {
        try await openLooks(window)
        try await window.wait("the filter") { try await window.holds("document.querySelector('.pill[aria-pressed=true]').textContent === 'Waiting60'") }
        try await window.wait("the second page") {
            try await window.run("document.querySelector('#main').scrollTop = 1e7")
            return try await window.holds("document.querySelectorAll('.card').length === 60")
        }
        for _ in 0..<2 {
            try await window.run("document.querySelector('#main').scrollTop += document.querySelector('.card[data-item=i70]').getBoundingClientRect().top - 60")
            try await window.settles()
        }
        try await window.run("document.querySelector('.card[data-item=i71] header').click()")
        try await window.wait("the note") { window.note.contains(#""item":"i71""#) && window.note.contains(#""round":"looks""#) }
    }

    @MainActor
    func testADroppedConnectionComesBackToTheSameRoundFilterItemAndPlace() async throws {
        let network = try ReconnectNetwork()
        try await review(network) { window, fixture in
            try await openOlderRound(window)
            let before = try await Sight(window)
            XCTAssertEqual(before.words, ["Looks", "Waiting60", "Look 1071", ""])
            XCTAssertEqual(try XCTUnwrap(before.places["i70"]), 60, accuracy: 3)
            for _ in 0..<2 {
                try await drop(window, network, fixture)
                _ = try await window.opens("Looks")
                try await window.settles()
                try await Sight(window).assertStands(before)
            }
            // The owner goes on. Nothing pulls the page back to the place before the drop.
            try await window.run("document.querySelector('#main').scrollTop -= 700")
            try await window.settles()
            let after = try await Sight(window)
            XCTAssertNotEqual(after.places, before.places)
            XCTAssertEqual(after.words.prefix(2), before.words.prefix(2))
            // The selected one goes with the owner (CL-1023).
            XCTAssertNotNil(after.places[after.words[2].replacing("Look 10", with: "i")], "\(after)")
        }
    }

    @MainActor
    func testADropKeepsTheFilterWhenTheItemWasDecidedAndLeavingForgetsThePlace() async throws {
        let network = try ReconnectNetwork()
        try await review(network) { window, fixture in
            try await openOlderRound(window)
            let before = try await Sight(window), place = try XCTUnwrap(before.places["i70"])
            try await drop(window, network, fixture) { _ = network.accepted.add(71) }
            _ = try await window.opens("Looks")
            try await window.settles()
            let now = try await Sight(window)
            XCTAssertEqual(now.words, ["Looks", "Waiting59", "", ""], "Neither the filter nor the item of the owner moves")
            XCTAssertEqual(try XCTUnwrap(now.places["i70"]), place, accuracy: 1.5)
            window.state.mediaProject = nil
            try await window.wait("the tickets") {
                try await window.holds("document.querySelector('#main-heading')?.textContent.includes('Tickets')")
            }
            XCTAssertEqual(window.note, "")
            window.state.mediaProject = "p".opaqueID
            let page = try await window.opens("Newer")
            XCTAssertFalse(page.isHidden, "A new visit opens the first round that waits")
        }
    }

    /// A connection that ended closes the whole workspace. Connect opens it again, and the window goes back to its tab by itself.
    @MainActor
    func testAClosedWorkspaceComesBackToTheSamePlaceToo() async throws {
        let network = try ReconnectNetwork()
        try await review(network) { window, fixture in
            try await openOlderRound(window)
            let before = try await Sight(window), connection = window.runtime.connection
            await connection.stopWatching()
            connection.clearConnection()
            try await window.wait("the closed workspace") { window.page == nil && window.state.mediaProject == nil }
            connection.startWatching(fixture.client)
            _ = try await window.opens("Looks")
            try await window.settles()
            try await Sight(window).assertStands(before)
        }
    }

    @MainActor
    func testThePlaceStaysInItsProjectConnectionAndVisit() throws {
        let name = "desktop-place-\(UUID())", defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let client = server.client(storage: MemoryVault(), device: SoftwareDevice()), other = server.client(storage: MemoryVault(), device: SoftwareDevice())
        let state = WorkspaceWindowState(windowID: nil, preferences: defaults), preference = state.sharedMedia, place = preference.place
        func keep() { place.keep("note", project: "p", client: client) }
        func note() -> String { place.note(project: "p", client: client) }
        state.watcher.available = true
        state.mediaProject = "p".opaqueID
        keep()
        XCTAssertEqual([note(), place.note(project: "q", client: client), place.note(project: "p", client: other)], ["note", "", ""])
        state.mediaProject = "p".opaqueID
        XCTAssertEqual(note(), "note", "The same project is the same visit")
        let endings: [(String, () -> Void)] = [
            ("another project", { state.mediaProject = "q".opaqueID }), ("another tab", { state.mediaProject = nil }),
            ("an alert", { state.openInbox(project: "p", kind: "media", id: "take") }),
            ("a page that failed", { preference.fallback(.revoked) }),
        ]
        for (what, end) in endings {
            state.mediaProject = "p".opaqueID
            keep()
            end()
            XCTAssertEqual(note(), "", what)
        }
        state.mediaProject = "p".opaqueID
        keep()
        state.watcher.available = false
        state.mediaProject = nil
        XCTAssertEqual(note(), "note", "The connection closed the workspace, not the owner")
        XCTAssertFalse(String(describing: defaults.persistentDomain(forName: name) ?? [:]).contains("note"), "The place is never saved")
    }
}
