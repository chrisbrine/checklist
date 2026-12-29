import CoreMedia
import ChecklistTransportCore
@testable import ChecklistSharedWeb
@testable import ChecklistTransport
import CoreImage
import XCTest

private actor HeldTransfers {
    private var calls: [String] = []
    private var waiting: [String: CheckedContinuation<Void, Never>] = [:]
    private var peak = 0

    func hold(_ name: String) async {
        calls.append(name)
        peak = max(peak, waiting.count + 1)
        await withCheckedContinuation { waiting[name] = $0 }
    }

    func release(_ name: String) { waiting.removeValue(forKey: name)?.resume() }
    func snapshot() -> ([String], Int) { (calls, peak) }
}

final class DesktopProtocolTests: XCTestCase {
    let project = DesktopProject(id: "p", name: "Project")
    let data = Data("0123456789".utf8)
    var path: String { "/v1/workspace?surface=requests&project_id=p1_70&owner_inbox_kind=media&limit=50" }

    private func url(_ route: String, version: String = "9") throws -> URL {
        try XCTUnwrap(URL(string: "checklist-app://localhost/v1/web/projects/p1_70/\(route)?object_version=\(version)&sha256=\(data.sha256)"))
    }

    func testExactByteRangesAndRefusals() throws {
        let key = try AssetKey(url("media/r/i/t/f"), project: project)
        let file = try VerifiedAsset(key: key, version: 9, expectedSize: 10, bytes: data)
        let whole = file.response(nil)
        XCTAssertEqual(whole.status, 200)
        XCTAssertEqual(whole.body, data)
        XCTAssertEqual(whole.headers["Content-Length"], "10")
        for (range, expected, text) in [("2-5", "2-5", "2345"), ("8-", "8-9", "89"), ("0-0", "0-0", "0"),
                                        ("-1", "9-9", "9"), ("-4", "6-9", "6789"), ("-99", "0-9", "0123456789"),
                                        ("1-10", "1-9", "123456789"), ("8-999", "8-9", "89")] {
            let reply = file.response("bytes=" + range)
            XCTAssertEqual(reply.status, 206, range)
            XCTAssertEqual(reply.headers["Content-Range"], "bytes \(expected)/10")
            XCTAssertEqual(reply.headers["Accept-Ranges"], "bytes")
            XCTAssertEqual(reply.headers["Content-Length"], String(text.count))
            XCTAssertEqual(reply.body, Data(text.utf8))
        }
        for invalid in ["-0", "-", "10-", "5-4", "0-1,4-7", "1- 2", "1-+2", "18446744073709551617-"] {
            let reply = file.response("bytes=" + invalid)
            XCTAssertEqual(reply.status, 416, invalid)
            XCTAssertEqual(reply.headers["Content-Range"], "bytes */10")
            XCTAssertTrue(reply.body.isEmpty)
        }
        XCTAssertThrowsError(try VerifiedAsset(key: key, version: 8, expectedSize: 10, bytes: data))
        XCTAssertThrowsError(try VerifiedAsset(key: key, version: 9, expectedSize: 9, bytes: data))
        XCTAssertThrowsError(try VerifiedAsset(key: key, version: 9, expectedSize: 10, bytes: Data(repeating: 0, count: 10)))
    }

    func testOnlyCanonicalCurrentProjectFiles() throws {
        for route in ["icon/object", "tickets/t/attachments/a/original", "tickets/t/attachments/a/preview", "media/r/i/t/f"] {
            XCTAssertNoThrow(try AssetKey(url(route), project: project))
            XCTAssertThrowsError(try AssetKey(url(route, version: "09"), project: project))
            XCTAssertThrowsError(try AssetKey(url(route), project: DesktopProject(id: "q", name: "Other")))
        }
        for route in ["icon/%2E", "icon/%2f", "icon/%61", "icon/", "media/r/i/t", "tickets/t/attachments/a/token"] {
            XCTAssertThrowsError(try AssetKey(url(route), project: project), route)
        }
        for raw in ["https://localhost/", "checklist-app://a@localhost/", "checklist-app://localhost:1/",
                    "checklist-app://localhost/index.html", "checklist-app://localhost/?q=1", "checklist-app://localhost/%2e/"] {
            XCTAssertFalse(DesktopHost.document(try XCTUnwrap(URL(string: raw))))
        }
    }

    func testStrictRequestContract() throws {
        let values = ["number": "3", "version": "1", "operation": "read", "view": "v", "path": path, "validator": ""]
        XCTAssertEqual(try DesktopRequest(values, view: "v", after: 2).operation, .read)
        for (key, value) in ["operation": "sign", "view": "w", "version": "0", "number": "2",
                             "capabilities": "write", "path": String(repeating: "a", count: 16_385)] {
            var bad = values
            bad[key] = value
            XCTAssertThrowsError(try DesktopRequest(bad, view: "v", after: 2))
        }
        let note = ["number": "3", "version": "1", "operation": "place", "view": "v", "place": String(repeating: "é", count: 4000)]
        XCTAssertEqual(try DesktopRequest(note, view: "v", after: 2).fields, ["place": note["place"]])
        for change in [["place": note["place"]! + "a"], ["round": "r"], ["operation": "open"]] {
            XCTAssertThrowsError(try DesktopRequest(note.merging(change) { $1 }, view: "v", after: 2))
        }
    }

    @MainActor
    func testPreferencePerPageAndWindowAndRecovery() throws {
        let name = "org.checklist.test." + UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        let page = PagePreference(window: nil, defaults: defaults)
        let other = PagePreference(window: UUID(), defaults: defaults)
        for reason in [DesktopFailure.assets, .timeout, .handshake, .terminated, .revoked, .scope, .projects] {
            page.fallback(reason)
            XCTAssertEqual(page.reason, reason.rawValue)
            XCTAssertNil(other.reason)
            XCTAssertNil(PagePreference(window: nil, defaults: defaults, page: "tickets").reason)
            page.retry()
            XCTAssertNil(page.reason)
        }
        let retired = ["number": "1", "version": "1", "operation": "native", "view": "v"]
        XCTAssertThrowsError(try DesktopRequest(retired, view: "v", after: 0))
    }

    @MainActor
    func testQuietStreamAndReplayWithLocalIdentityOnly() throws {
        let stream = DesktopStream(project: project.id)
        let data = Data(#"{"event_id":"private-cursor","project_id":"p","entity_kind":"media_item","entity_id":"i","kind":"media_updated"}"#.utf8)
        let change = try JSONDecoder().decode(ResourceInvalidation.self, from: data)
        var frames: [Wire] = []
        stream.send = { frames.append($0) }
        try stream.subscribe(after: "view_0")
        XCTAssertThrowsError(try stream.subscribe(after: "view_0"))
        var elapsed = 0, last = 0
        while elapsed < 600 {
            elapsed += DesktopStream.interval
            stream.heartbeat()
            XCTAssertLessThan(elapsed - last, 35)
            XCTAssertEqual(frames.last?["type"] as? String, "heartbeat")
            last = elapsed
        }
        XCTAssertTrue(stream.subscribed)
        stream.unsubscribe()
        frames = []
        stream.receive([change], reset: false)
        XCTAssertTrue(frames.isEmpty)
        try stream.subscribe(after: "view_0")
        XCTAssertEqual(frames.count, 1)
        XCTAssertEqual(frames[0]["sequence"] as? Int, 1)
        XCTAssertEqual(frames[0]["project"] as? String, "p")
        XCTAssertEqual(frames[0]["kind"] as? String, "media_item")
        XCTAssertEqual(frames[0]["id"] as? String, "i")
        XCTAssertFalse(String(describing: frames).contains("private-cursor"))
        stream.unsubscribe()
        stream.receive([], reset: true)
        try stream.subscribe(after: "view_1")
        XCTAssertEqual(frames.last?["type"] as? String, "reset")
    }

    @MainActor
    func testMixedTransferQueueHandsOffInOrderAndCancelsWaiter() async throws {
        let queue = TransferQueue(), held = HeldTransfers()
        var jobs: [Task<Void, Error>] = []
        let order = ["native", "take", "cancel", "icon", "attachment"]
        for (index, name) in order.enumerated() {
            jobs.append(Task { try await queue.run { await held.hold(name) } })
            let end = ContinuousClock.now + .seconds(2)
            while ContinuousClock.now < end {
                let count = await held.snapshot().0.count + (await queue.queued)
                if count == index + 1 { break }
                await Task.yield()
            }
        }
        jobs[2].cancel()
        _ = await jobs[2].result
        for id in [0, 1, 3, 4] {
            let end = ContinuousClock.now + .seconds(2)
            while await !held.snapshot().0.contains(order[id]), ContinuousClock.now < end { await Task.yield() }
            await held.release(order[id])
            try await jobs[id].value
        }
        let (calls, peak) = await held.snapshot()
        XCTAssertEqual(calls, ["native", "take", "icon", "attachment"])
        XCTAssertEqual(peak, 2)
    }

    func testSharedAdapterBootstrapLoadsVerifiedBundleModule() {
        let view = UUID()
        let plain = DesktopAdapter.source(view: view, script: nil)
        XCTAssertTrue(plain.contains(#"import("checklist-app://localhost/desktop-adapter.js")"#))
        XCTAssertTrue(plain.contains("installDesktopAdapter"))
        XCTAssertTrue(plain.contains(#"modifier: "⌘""#))
        XCTAssertTrue(plain.contains("readOnly: true"))
        XCTAssertTrue(plain.contains("configure: null"))
        XCTAssertTrue(plain.contains(view.uuidString))
        XCTAssertFalse(plain.contains("new ReadableStream"))

        let custom = DesktopAdapter.source(view: view, script: "window.customReady = true;")
        XCTAssertTrue(custom.contains("configure: ({capabilities, request}) => {"))
        XCTAssertTrue(custom.contains("window.customReady = true;"))
    }

    func testStraightRGBAAndTimeBounds() throws {
        let image = CIImage(color: CIColor(red: 1, green: 0, blue: 0, alpha: 0.5)).cropped(to: CGRect(x: 0, y: 0, width: 3, height: 2))
        let frame = try DesktopFrame.render(image, time: .zero, duration: .init(value: 1, timescale: 8))
        let bytes = try XCTUnwrap(Data(base64Encoded: frame["bytes"] as? String ?? ""))
        XCTAssertEqual(bytes.count, 24)
        // The two rounded 8-bit conversions can lose two red levels at half alpha.
        XCTAssertEqual(bytes[0], 255, accuracy: 2)
        XCTAssertEqual(bytes[3], 128, accuracy: 1)
        XCTAssertEqual(frame["durationUs"] as? Int, 125000)
        XCTAssertThrowsError(try DesktopFrame.render(image, time: .invalid, duration: .zero))
    }
}
