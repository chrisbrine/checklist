import AppKit
import WebKit
import XCTest
@testable import ChecklistWebBridge

/// Only native service replies are scripted. WebKit loads the production HTML, modules, CSS and Wasm.
private struct PageBackend: WebBridgeBackend {
    func bootstrap() async throws {}

    func read(path: String) async throws -> BridgeReply {
        if path == "/v1/workspace/bootstrap" {
            return .json("""
                {"data":{"projects":[{"id":"p","selector":"p1_70","name":"Painted project",
                "tickets_readable":true,"revision":"1"}]},"events_covered":false,"event_cursor":null}
                """)
        }
        guard path.hasPrefix("/v1/tickets?") else { throw BridgeUnavailable() }
        return .json("""
            {"data":{"schema_version":1,"tickets_page":{"project_id":null,"units":[],"has_more":false,
            "next_cursor":null,"facets":{"statuses":[],"tags":[],"epics":[],"triages":[]},
            "counts":{"scoped":"0","matched":"0","categories":[]}}}}
            """)
    }

    func write(_ command: BridgeWrite) async throws -> BridgeReply { throw BridgeUnavailable() }

    func events(cursor: String?, frame: @escaping @Sendable (BridgeFrame) async -> Void) async throws {
        throw BridgeUnavailable()
    }
}

@MainActor
private final class PageBridge: NSObject, WKScriptMessageHandler {
    weak var page: WKWebView?
    private lazy var router = WebBridgeRouter(backend: PageBackend()) { [weak self] message in
        await self?.deliver(message)
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.frameInfo.isMainFrame, message.frameInfo.securityOrigin.protocol == WebBundle.scheme,
              let request = try? BridgeRequest(message: message.body) else { return XCTFail("Invalid page request") }
        Task { await router.receive(request) }
    }

    private func deliver(_ message: [String: any Sendable]) async {
        do {
            _ = try await page?.callAsyncJavaScript("globalThis.__checklistMacBridge.deliver(message)",
                                                    arguments: ["message": message], contentWorld: .page)
        } catch { XCTFail("Cannot deliver native reply: \(error)") }
    }
}

final class WebPageTests: XCTestCase {
    private func builtPage() throws -> WebBundle {
        if let path = ProcessInfo.processInfo.environment["CHECKLIST_WEB_APP_DIR"] {
            return WebBundle(root: URL(fileURLWithPath: path, isDirectory: true))
        }
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { root.deleteLastPathComponent() }
        let staged = root.appendingPathComponent(".local/build/macos-web-shell/WebApp")
        guard FileManager.default.fileExists(atPath: staged.path) else {
            throw XCTSkip("Stage the shared page with apps/web/build.sh and set CHECKLIST_WEB_APP_DIR")
        }
        return WebBundle(root: staged)
    }

    func testEveryBuiltScriptHasTheJavaScriptType() throws {
        let bundle = try builtPage()
        let names = try FileManager.default.contentsOfDirectory(atPath: bundle.root.path)
        let scripts = names.filter { $0.hasSuffix(".js") }.sorted()
        XCTAssertTrue(scripts.contains("main.js"))
        for name in scripts {
            let reply = bundle.reply(for: WebBundle.start.appendingPathComponent(name))
            XCTAssertEqual(reply.status, 200, name)
            XCTAssertEqual(reply.headers["Content-Type"], "text/javascript; charset=utf-8", name)
        }
        print("Checked script routes: \(scripts.joined(separator: ", "))")
    }

    @MainActor
    func testBuiltPagePaintsNativeProjectName() async throws {
        let bundle = try builtPage()
        XCTAssertEqual(bundle.reply(for: WebBundle.start).status, 200)
        let bridge = PageBridge()
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        configuration.setURLSchemeHandler(WebBundleSchemeHandler(bundle: bundle), forURLScheme: WebBundle.scheme)
        configuration.userContentController.add(bridge, name: "checklist")
        let page = WKWebView(frame: CGRect(x: 0, y: 0, width: 1100, height: 740), configuration: configuration)
        bridge.page = page
        defer {
            page.stopLoading()
            configuration.userContentController.removeScriptMessageHandler(forName: "checklist")
        }
        page.load(URLRequest(url: WebBundle.start))
        let rect = try await projectBounds(page)
        XCTAssertNil(page.window)
        let contrast = try await labelContrast(page, rect: rect)
        print("WebKit rendered 'Painted project' at \(rect), brightness range \(contrast)")
        XCTAssertGreaterThan(contrast, 0.3, "The project label has no visible ink")
    }

    @MainActor
    private func projectBounds(_ page: WKWebView) async throws -> CGRect {
        let deadline = ContinuousClock.now + .seconds(10)
        let script = """
            (() => {
              const label = document.querySelector('#projects button > span:last-child');
              if (label?.innerText !== 'Painted project' || !document.querySelector('#list .summary')) return null;
              const {x, y, width, height} = label.getBoundingClientRect();
              return [x, y, width, height];
            })()
            """
        while ContinuousClock.now < deadline {
            if let values = try await page.evaluateJavaScript(script) as? [Double], values.count == 4 {
                let rect = CGRect(x: values[0], y: values[1], width: values[2], height: values[3])
                XCTAssertFalse(rect.isEmpty)
                XCTAssertTrue(page.bounds.contains(rect))
                return rect
            }
            try await Task.sleep(for: .milliseconds(50))
        }
        let text = try await page.evaluateJavaScript("document.body?.innerText") as? String
        XCTFail("Timed out waiting for the native project and decoded list. Page read \(text ?? "nothing")")
        throw URLError(.timedOut)
    }

    /// A transparent label still has text, its normal bounds and the same page state.
    /// Sample only the text box, excluding icons and button borders.
    @MainActor
    private func labelContrast(_ page: WKWebView, rect: CGRect) async throws -> CGFloat {
        let config = WKSnapshotConfiguration()
        config.rect = rect.integral
        let image = try await page.takeSnapshot(configuration: config)
        let bitmap = try XCTUnwrap(image.tiffRepresentation.flatMap(NSBitmapImageRep.init(data:)))
        var dark: CGFloat = 1
        var light: CGFloat = 0
        for y in 0..<bitmap.pixelsHigh {
            for x in 0..<bitmap.pixelsWide {
                let color = try XCTUnwrap(bitmap.colorAt(x: x, y: y)?.usingColorSpace(.genericGray))
                dark = min(dark, color.whiteComponent)
                light = max(light, color.whiteComponent)
            }
        }
        return light - dark
    }
}
