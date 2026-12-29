import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistSharedWeb

final class WebBundleTests: XCTestCase {
    private var root: URL!

    private var scratch: URL!
    private var files: [[String: Any]] = []
    private var manifest: URL { root.appendingPathComponent("asset-manifest.json") }

    override func setUpWithError() throws {
        scratch = FileManager.default.temporaryDirectory.appendingPathComponent("web-bundle-\(UUID().uuidString)")
        root = scratch.appendingPathComponent("WebApp", isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        let script = "text/javascript; charset=utf-8"
        let types = ["index.html": "text/html; charset=utf-8", "style.css": "text/css; charset=utf-8",
                     "manifest.webmanifest": "application/manifest+json; charset=utf-8", "checklist_web_core.js": script,
                     "checklist_web_core_bg.wasm": "application/wasm", "main.js": script, "host.js": script]
        files = try types.sorted { $0.key < $1.key }.map { try add($0.key, type: $0.value) }
        try write(["schema_version": 1, "files": files])
    }

    private func add(_ name: String, type: String) throws -> [String: Any] {
        let body = Data(name.utf8)
        try body.write(to: root.appendingPathComponent(name))
        return ["path": name, "media_type": type, "bytes": body.count, "sha256": body.sha256]
    }

    private func write(_ document: [String: Any]) throws {
        try JSONSerialization.data(withJSONObject: document).write(to: manifest)
    }

    override func tearDownWithError() throws {
        let trash = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".Trash")
        try FileManager.default.moveItem(at: scratch, to: trash.appendingPathComponent(scratch.lastPathComponent))
    }

    private func url(_ text: String) -> URL { URL(string: text)! }

    func testNewScriptRequiresOnlyTheManifestAndMetadataItselfIsPrivate() throws {
        let script = "text/javascript; charset=utf-8"
        let extra = try add("z-future.js", type: script)
        let address = WebBundle.start.appendingPathComponent("z-future.js")
        let older = WebBundle(root: root)
        XCTAssertEqual(older.reply(for: address).status, 404)
        try write(["schema_version": 1, "files": files + [extra]])
        let bundle = WebBundle(root: root)
        let reply = bundle.reply(for: address)
        XCTAssertEqual(reply.status, 200)
        XCTAssertEqual(reply.headers["Content-Type"], script)
        XCTAssertEqual(reply.body, Data("z-future.js".utf8))
        XCTAssertEqual(bundle.reply(for: WebBundle.start.appendingPathComponent("asset-manifest.json")).status, 404)
        XCTAssertEqual(older.reply(for: address).status, 404)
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

    func testRefusesSymlinksEvenWhenTheBytesMatch() throws {
        let bundle = WebBundle(root: root)
        let host = root.appendingPathComponent("host.js")
        let address = WebBundle.start.appendingPathComponent("host.js")
        let outside = scratch.appendingPathComponent("host.js")
        try FileManager.default.moveItem(at: host, to: outside)
        XCTAssertEqual(bundle.reply(for: address).status, 404)
        try FileManager.default.createSymbolicLink(at: host, withDestinationURL: outside)
        XCTAssertEqual(bundle.reply(for: address).status, 404)
        let index = scratch.appendingPathComponent("inventory")
        try FileManager.default.moveItem(at: manifest, to: index)
        try FileManager.default.createSymbolicLink(at: manifest, withDestinationURL: index)
        XCTAssertEqual(WebBundle(root: root).reply(for: WebBundle.start).status, 404)
    }

    func testChecksLengthAndHashOnEachRead() throws {
        let bundle = WebBundle(root: root)
        let index = root.appendingPathComponent("index.html")
        XCTAssertEqual(bundle.reply(for: WebBundle.start).status, 200)
        try Data("INDEX.HTML".utf8).write(to: index)
        XCTAssertEqual(bundle.reply(for: WebBundle.start).status, 404)
        try Data("index.html".utf8).write(to: index)
        try rejectEntry(["bytes": 11], for: "index.html")
        try rejectEntry(["sha256": String(repeating: "0", count: 64)], for: "index.html")
    }

    private func rejectEntry(_ change: [String: Any], for name: String = "host.js") throws {
        let wrong = files.map { row in
            row["path"] as? String == name ? row.merging(change) { _, new in new } : row
        }
        try write(["schema_version": 1, "files": wrong])
        XCTAssertEqual(WebBundle(root: root).reply(for: WebBundle.start).status, 404, String(describing: change))
    }

    func testClosedSchemaAndSortedUniqueEntries() throws {
        let invalid: [[String: Any]] = [
            ["schema_version": 1, "files": files, "unknown": 0], ["schema_version": true, "files": files],
            ["schema_version": 2, "files": files], ["schema_version": 1, "files": []],
            ["schema_version": 1, "files": Array(files.dropLast())], ["schema_version": 1, "files": Array(files.reversed())],
            ["schema_version": 1, "files": files + [files.last!]],
            ["schema_version": 1, "files": files + (100...349).map { n in files[0].merging(["path": "z\(n).js"]) { _, new in new } }],
        ]
        for document in invalid {
            try write(document)
            XCTAssertEqual(WebBundle(root: root).reply(for: WebBundle.start).status, 404)
        }
        let repeated = try JSONSerialization.data(withJSONObject: files)
        try (Data(#"{"schema_version":2,"schema_version":1,"files":"#.utf8) + repeated + Data("}".utf8)).write(to: manifest)
        XCTAssertEqual(WebBundle(root: root).reply(for: WebBundle.start).status, 404)
        for change: [String: Any] in [["extra": 0], ["media_type": "text/plain"], ["bytes": true], ["bytes": -1],
                                    ["sha256": String(repeating: "A", count: 64)], ["sha256": "a"]] {
            try rejectEntry(change)
        }
    }

    func testPackagedInventoryAndNearMatches() throws {
        let rows = try files.map { file in
            let name = try XCTUnwrap(file["path"] as? String)
            let mime = try XCTUnwrap(file["media_type"] as? String)
            let body = Data(name.utf8)
            return #"{"path":"\#(name)","media_type":"\#(mime)","bytes":\#(body.count),"sha256":"\#(body.sha256)"}"#
        }
        let release = #"{"schema_version":1,"files":[\#(rows.joined(separator: ","))]}"# + "\n"
        try Data(release.utf8).write(to: manifest)
        XCTAssertTrue(WebBundle(root: root).verified(against: Data(release.utf8).sha256))
        for malformed in [
            release.replacingOccurrences(of: #""bytes":"#, with: #""bytes":1,"bytes":"#),
            release.replacingOccurrences(of: #""bytes":"#, with: #""by\u0074es":1,"bytes":"#),
            release.replacingOccurrences(of: "}]}", with: "},]}"),
            release.replacingOccurrences(of: "}]}", with: ",}]}"),
        ] {
            try Data(malformed.utf8).write(to: manifest)
            XCTAssertEqual(WebBundle(root: root).reply(for: WebBundle.start).status, 404)
        }
    }

    func testUnsafeAndUnsupportedManifestNamesInvalidateTheList() throws {
        for name in ["host/child.js", "host..js", "host\\file.js", "host%2Ejs", "host\n.js", "host.html",
                     "host.json", "host.webmanifest", "asset-manifest.json", "host.js/", "/host.js", "hóst.js", "host .js", "_host.js",
                     "host." + String(repeating: "a", count: 124) + ".js"] {
            try rejectEntry(["path": name])
        }
    }
}
