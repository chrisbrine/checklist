import Foundation
import XCTest
@testable import ChecklistWebBridge

final class WebBundleTests: XCTestCase {
    private var root: URL!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("web-bundle-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        for name in WebBundle.assets.keys { try Data(name.utf8).write(to: root.appendingPathComponent(name)) }
        try Data("secret".utf8).write(to: root.deletingLastPathComponent().appendingPathComponent("outside-\(root.lastPathComponent)"))
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: root.deletingLastPathComponent().appendingPathComponent("outside-\(root.lastPathComponent)"))
        try? FileManager.default.removeItem(at: root)
    }

    private func url(_ text: String) -> URL { URL(string: text)! }

    func testAllowlistIsTheExactMilestoneFourInventory() {
        XCTAssertEqual(WebBundle.assets.count, 26)
        XCTAssertEqual(WebBundle.assets.keys.filter { $0.hasSuffix(".js") }.count, 22)
        for name in ["index.html", "style.css", "manifest.webmanifest", "host.js", "write-view.js", "checklist_web_core_bg.wasm"] {
            XCTAssertNotNil(WebBundle.assets[name], name)
        }
        XCTAssertNil(WebBundle.assets["write.test.js"])
    }

    func testServesAllowlistedFilesWithExactTypesAndPolicy() {
        let bundle = WebBundle(root: root)
        let index = bundle.reply(for: url("checklist-app://localhost/"))
        XCTAssertEqual(index.status, 200)
        XCTAssertEqual(index.body, Data("index.html".utf8))
        XCTAssertEqual(index.headers["Content-Type"], "text/html; charset=utf-8")
        let expected = ["host.js": "text/javascript; charset=utf-8", "checklist_web_core_bg.wasm": "application/wasm",
                        "style.css": "text/css; charset=utf-8", "manifest.webmanifest": "application/manifest+json; charset=utf-8"]
        for (name, mime) in expected {
            let reply = bundle.reply(for: url("checklist-app://localhost/\(name)"))
            XCTAssertEqual(reply.status, 200, name)
            XCTAssertEqual(reply.headers["Content-Type"], mime, name)
            XCTAssertEqual(reply.headers["X-Content-Type-Options"], "nosniff")
            XCTAssertEqual(reply.headers["Cache-Control"], "no-store")
        }
        let policy = index.headers["Content-Security-Policy"] ?? ""
        XCTAssertTrue(policy.contains("script-src 'self' 'wasm-unsafe-eval' checklist-app:"))
        XCTAssertTrue(policy.contains("object-src 'none'") && policy.contains("frame-ancestors 'none'"))
        XCTAssertFalse(policy.contains("unsafe-inline"))
    }

    func testRefusesTraversalEncodingOtherOriginsAndUnlistedFiles() throws {
        let bundle = WebBundle(root: root)
        try Data("x".utf8).write(to: root.appendingPathComponent("extra.js"))
        let refused = [
            "checklist-app://localhost/../outside-\(root.lastPathComponent)", "checklist-app://localhost/%2e%2e/index.html",
            "checklist-app://localhost/host%2Ejs", "checklist-app://localhost/sub/host.js", "checklist-app://localhost/extra.js",
            "checklist-app://localhost/host.js?x=1", "checklist-app://localhost/host.js#x", "checklist-app://other/host.js",
            "checklist-app://localhost:8080/host.js", "https://localhost/host.js", "checklist-app://localhost/v1/projects",
            "checklist-app://localhost/write.test.js",
        ]
        for text in refused {
            XCTAssertEqual(bundle.reply(for: url(text)).status, 404, text)
            XCTAssertTrue(bundle.reply(for: url(text)).body.isEmpty, text)
        }
    }

    func testRefusesSymlinksAndMissingFiles() throws {
        let bundle = WebBundle(root: root)
        let host = root.appendingPathComponent("host.js")
        try FileManager.default.removeItem(at: host)
        XCTAssertEqual(bundle.reply(for: url("checklist-app://localhost/host.js")).status, 404)
        try FileManager.default.createSymbolicLink(
            at: host, withDestinationURL: root.deletingLastPathComponent().appendingPathComponent("outside-\(root.lastPathComponent)"))
        XCTAssertEqual(bundle.reply(for: url("checklist-app://localhost/host.js")).status, 404)
    }
}
