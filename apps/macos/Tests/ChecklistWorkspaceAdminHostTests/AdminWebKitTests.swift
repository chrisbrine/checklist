import ChecklistTransport
import WebKit
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistWorkspaceAdminHost

/// Load the production startup, registry and adapter. Only the feature page and desk are fixtures.
@MainActor
final class AdminWebKitTests: XCTestCase {
    private static let entry = """
        export function mountAdmin(root, port) {
          let shown;
          const paint = next => {
            shown = next;
            root.textContent = next.status + " " + next.display.name;
          };
          window.edit = async () => paint(await port.draft(shown.version, "edit_identity", {name:"Games"}));
          window.confirm = async () => paint(await port.propose(shown.version, "save_identity"));
          void port.read().then(paint);
          return {destroy() { root.replaceChildren(); window.wasDestroyed = true; }};
        }
        """

    private func built() throws -> URL {
        let directory = ProcessInfo.processInfo.environment["CHECKLIST_WEB_APP_DIR"]
        var base = URL(fileURLWithPath: #filePath)
        for _ in 0..<3 { base.deleteLastPathComponent() }
        let root = directory.map { URL(fileURLWithPath: $0) } ?? base.appendingPathComponent("WebApp")
        guard FileManager.default.fileExists(atPath: root.appendingPathComponent("workspace-admin.js").path) else {
            throw XCTSkip("Stage the shared administration bundle with CHECKLIST_WEB_APP_DIR")
        }
        return root
    }

    private func fixture(at root: URL, source: URL, area: String) throws -> String {
        let manifest = "asset-manifest.json"
        let data = try Data(contentsOf: source.appendingPathComponent(manifest))
        let document = try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        let replacements = ["workspace-admin-\(area)-page.js": Self.entry]
        let files = try XCTUnwrap(document["files"] as? [[String: Any]])
        var entries = [[String: Any]]()
        for entry in files {
            let name = try XCTUnwrap(entry["path"] as? String)
            guard replacements[name] == nil else { continue }
            try FileManager.default.copyItem(at: source.appendingPathComponent(name), to: root.appendingPathComponent(name))
            entries.append(entry)
        }
        for (name, content) in replacements {
            let bytes = Data(content.utf8)
            try bytes.write(to: root.appendingPathComponent(name))
            let mime = name.hasSuffix(".css") ? "text/css" : "text/javascript"
            entries.append(["path": name, "media_type": mime + "; charset=utf-8", "bytes": bytes.count, "sha256": bytes.sha256])
        }
        entries.sort { ($0["path"] as? String ?? "") < ($1["path"] as? String ?? "") }
        let encoded = try JSONSerialization.data(withJSONObject: ["schema_version": 1, "files": entries])
        try encoded.write(to: root.appendingPathComponent(manifest))
        return encoded.sha256
    }

    private func waitFor(_ script: String, on page: WKWebView) async throws {
        let end = ContinuousClock.now + .seconds(8)
        while ContinuousClock.now < end {
            if try await page.evaluateJavaScript(script) as? Bool == true { return }
            try await Task.sleep(for: .milliseconds(30))
        }
        XCTFail("The shared page did not reach " + script)
    }

    private func makeHost(_ root: URL, _ desk: FixtureDesk) throws -> DesktopHost {
        let source = PageSource(fetch: { _ in throw PageRefusal() }, load: { _, _ in throw PageRefusal() })
        let project = desk.projectID.map { PageProject(id: $0, name: "Fixture") }
        let registry = AdminRegistry.page(desk: desk, project: project)
        return DesktopHost(bundle: WebBundle(root: root), source: source, make: try XCTUnwrap(registry.page(desk.area.rawValue)))
    }

    private func stagedHost(_ desk: FixtureDesk) throws -> (DesktopHost, String) {
        let source = try built()
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent("admin-page-" + UUID().uuidString)
        try files.createDirectory(at: root, withIntermediateDirectories: false)
        addTeardownBlock {
            let manager = FileManager.default
            let trash = manager.homeDirectoryForCurrentUser.appendingPathComponent(".Trash")
            try manager.moveItem(at: root, to: trash.appendingPathComponent(root.lastPathComponent))
        }
        let pin = try fixture(at: root, source: source, area: desk.area.rawValue)
        return (try makeHost(root, desk), pin)
    }

    func testInstallationOnlyHostStartsWithNoProjectAndCannotAcquireOne() async throws {
        let desk = try FixtureDesk(AdminCase.load()[1])
        desk.projectID = nil
        let (host, pin) = try stagedHost(desk)
        defer { host.close() }
        let page = try XCTUnwrap(host.start(pin: pin))
        page.frame = CGRect(x: 0, y: 0, width: 720, height: 550)
        try await waitFor("document.body?.innerText.includes('ready Initial')", on: page)
        XCTAssertTrue(host.ready)
        XCTAssertTrue(host.scope.ids.isEmpty)
        var failure: DesktopFailure?
        host.onFailure = { failure = $0 }
        host.follow([PageProject(id: "p", name: "First")])
        XCTAssertEqual(failure, .projects)
        XCTAssertTrue(host.closed)
        XCTAssertTrue(host.scope.ids.isEmpty)
        XCTAssertEqual(desk.ends, 1)
    }

    func testRealDesktopAdapterReadsSavesAndReconcilesThenRevokes() async throws {
        let desk = try FixtureDesk(AdminCase.load()[0])
        let (host, pin) = try stagedHost(desk)
        defer { host.close() }
        var failure: DesktopFailure?
        host.onFailure = { failure = $0 }
        let page = try XCTUnwrap(host.start(pin: pin))
        page.frame = CGRect(x: 0, y: 0, width: 720, height: 550)
        try await waitFor("document.body?.innerText.includes('ready Initial')", on: page)
        XCTAssertTrue(host.ready)
        _ = try await page.callAsyncJavaScript("await window.edit()", arguments: [:], contentWorld: .page)
        XCTAssertEqual(desk.title, "Games")
        XCTAssertEqual(desk.saves, 1)
        let browser = try XCTUnwrap(page as? MediaBrowser)
        let click = try XCTUnwrap(NSEvent.mouseEvent(with: .leftMouseDown, location: .zero, modifierFlags: [],
            timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: 0, context: nil, eventNumber: 1, clickCount: 1, pressure: 1))
        browser.press.genuine = { _ in true }
        browser.press.began(click)
        _ = try await page.callAsyncJavaScript("await window.confirm()", arguments: [:], contentWorld: .page)
        try await waitFor("document.body.innerText.includes('recorded Games')", on: page)
        XCTAssertEqual(desk.proposals, 1)
        host.stream.restart()
        try await waitFor("window.wasDestroyed && document.body.innerText.includes('ready Games')", on: page)
        XCTAssertNil(failure)
        host.end("p")
        XCTAssertEqual(failure, .revoked)
        XCTAssertTrue(page.isHidden)
        XCTAssertEqual(desk.ends, 1)
    }
}
