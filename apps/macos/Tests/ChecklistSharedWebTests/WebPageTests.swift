import AppKit
import WebKit
import XCTest
@testable import ChecklistSharedWeb

import ChecklistTransport

actor Fixture {
    static let pixel = Data(base64Encoded: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")!
    let media: Data
    let filename: String

    init(media: Data = Fixture.pixel, filename: String = "test.png") { self.media = media; self.filename = filename }

    var title = "First take"
    var lists = 0
    var icons = 0

    func change() { title = "Changed take" }

    func read(_ query: ProjectionQuery) throws -> (Data, String?) {
        if query.path.dropFirst(6).first == "media" { throw ClientError.refused(status: 404, code: "NOT_FOUND") }
        if query.path.last != "workspace" {
            let object = #""version":"1","sha256":"\#(Self.pixel.sha256)""#
            if query.path.last == "attachments" {
                let row = #"{"task_id":"ticket","id":"a","project_id":"p",\#(object),"preview":{\#(object)}}"#
                return (Data(#"{"data":{"rows":[\#(row)]}}"#.utf8), "native-secret-canary")
            }
            icons += 1
            return (Data(#"{"data":{"item":{"icon":{"object_id":"pic",\#(object)}}}}"#.utf8), "native-secret-canary")
        }
        lists += 1
        let body = """
        {"data":{"schema_version":1,"project_id":"p","parent_id":null,"has_more":false,"next_cursor":null,
        "review_type_count":"1","review_count":"1","open_count":"1","snoozed_count":"0","answered_count":"0",
        "rows":[{"id":"i","project_id":"p","task_id":null,"revision":"1","form_revision":"1","kind":"media",
        "target_id":"t","round_id":"r","title":"\(title)","status":"open","blocking":false,"created_at":"2026-12-22T12:00:00Z",
        "originals":[{"reference_id":"ref","version":"1","sha256":"\(media.sha256)",
        "filename":"\(filename)","size":"\(media.count)","candidate":null,"reference":null}]}]},"event_cursor":"native-secret-canary",
        "token":"native-secret-canary","key":"native-secret-canary","signature":"native-secret-canary",
        "admission":"native-secret-canary","pairing_code":"native-secret-canary"}
        """
        return (Data(body.utf8), title)
    }
}

final class WebPageTests: XCTestCase {
    func builtPage() throws -> WebBundle {
        if let path = ProcessInfo.processInfo.environment["CHECKLIST_WEB_APP_DIR"] {
            return WebBundle(root: URL(fileURLWithPath: path, isDirectory: true))
        }
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0..<3 { root.deleteLastPathComponent() }
        let release = root.appendingPathComponent("WebApp")
        guard FileManager.default.fileExists(atPath: release.path) else {
            throw XCTSkip("Stage the shared page with apps/web/build.sh and set CHECKLIST_WEB_APP_DIR")
        }
        return WebBundle(root: release)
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
    func start(_ fixture: Fixture, content: WKUserContentController = .init()) throws -> (DesktopHost, WKWebView) {
        let bundle = try builtPage()
        let host = DesktopHost(bundle: bundle, project: .init(id: "p", name: "Painted project"),
                               fetch: { try await fixture.read($0) }, load: { key, size in
                                   let bytes = size == nil ? Fixture.pixel : fixture.media
                                   return try VerifiedAsset(key: key, version: 1, expectedSize: size ?? Int64(bytes.count), bytes: bytes)
                               })
        host.trace = { message in
            XCTAssertFalse(String(describing: message).contains("native-secret-canary"))
        }
        host.scheme.trace = { response, body in
            let canary = "native-secret-canary"
            XCTAssertFalse(String(describing: response.allHeaderFields).contains(canary))
            XCTAssertFalse(response.url?.absoluteString.contains(canary) == true)
            XCTAssertNil(body.range(of: Data(canary.utf8)))
        }
        host.onFailure = { XCTFail($0.rawValue) }
        let pin = try Data(contentsOf: bundle.root.appendingPathComponent("asset-manifest.json")).sha256
        let page = try XCTUnwrap(host.start(pin: pin, content: content))
        page.frame = CGRect(x: 0, y: 0, width: 1100, height: 740)
        return (host, page)
    }

    @MainActor
    func testBuiltPagePaintsNativeProjectName() async throws {
        let fixture = Fixture()
        let (host, page) = try start(fixture)
        defer { host.close() }
        let rect = try await projectBounds(page)
        XCTAssertNil(page.window)
        let contrast = try await labelContrast(page, rect: rect)
        print("WebKit rendered 'Painted project' at \(rect), brightness range \(contrast)")
        XCTAssertGreaterThan(contrast, 0.3, "The project label has no visible ink")
        let window = try liveWindow(page)
        defer { window.close() }
        try await waitForSubscription(host)
        XCTAssertTrue(host.ready)
        var failure: DesktopFailure?
        host.onFailure = { failure = $0 }
        host.webViewWebContentProcessDidTerminate(page)
        XCTAssertTrue(page.isHidden)
        XCTAssertEqual(failure, .terminated)
    }

    @MainActor
    func wait(_ script: String, in page: WKWebView) async throws {
        let end = ContinuousClock.now + .seconds(5)
        while ContinuousClock.now < end {
            if try await page.evaluateJavaScript(script) as? Bool == true { return }
            try await Task.sleep(for: .milliseconds(40))
        }
        XCTFail("Page condition failed: " + script)
    }

    @MainActor
    func testRenderedImageAndReconciledReconnect() async throws {
        let fixture = Fixture()
        let (host, page) = try start(fixture)
        let window = MovieWindow(contentRect: page.frame, styleMask: .borderless, backing: .buffered, defer: false)
        try window.host(page)
        defer { host.close(); window.close() }
        try await wait("!document.hidden", in: page)
        _ = try await projectBounds(page)
        let source = "/v1/web/projects/p1_70/media/r/i/t/ref?object_version=1&sha256=" + Fixture.pixel.sha256
        let result = try await page.callAsyncJavaScript("""
            const r = await fetch(path, {headers: {Range: "bytes=0-3"}});
            return [r.status, r.headers.get("Content-Range"), Array.from(new Uint8Array(await r.arrayBuffer()))];
            """, arguments: ["path": source], contentWorld: .page) as? [Any]
        XCTAssertEqual(result?[0] as? Int, 206)
        XCTAssertEqual(result?[1] as? String, "bytes 0-3/\(Fixture.pixel.count)")
        XCTAssertEqual(result?[2] as? [Int], [137, 80, 78, 71])
        let initialIcons = await fixture.icons, initialReads = await fixture.lists
        _ = try await page.callAsyncJavaScript("""
            addEventListener("checklistChange", e => { window.lastChange = e.detail; }, {once:true});
            await checklistDesktop.request('unsubscribe');
            """, contentWorld: .page)
        await fixture.change()
        let data = Data(#"{"event_id":"private","project_id":"p","entity_kind":"media_item","entity_id":"i","kind":"media_updated"}"#.utf8)
        let change = try JSONDecoder().decode(ResourceInvalidation.self, from: data)
        host.stream.receive([change], reset: false)
        let count = await fixture.lists
        XCTAssertEqual(count, initialReads)
        _ = try await page.callAsyncJavaScript("await checklistDesktop.request('subscribe', {after:'view_0'})", contentWorld: .page)
        try await wait("document.querySelector('#list').innerText.includes('Changed take')", in: page)
        let event = try await page.evaluateJavaScript("[lastChange.project,lastChange.kind,lastChange.id,String(lastChange.sequence)]")
        XCTAssertEqual(event as? [String], ["p", "media_item", "i", "1"])
        let reads = await (fixture.lists, fixture.icons)
        XCTAssertEqual(reads.0, initialReads + 1)
        XCTAssertEqual(reads.1, initialIcons)
    }

    @MainActor
    func testFileRoutesInsidePageAndRevocation() async throws {
        let (host, page) = try start(Fixture())
        defer { host.close() }
        _ = try await projectBounds(page)
        let files = try await page.callAsyncJavaScript("""
            const root = "/v1/projects/p1_70";
            for (const path of [root, root + "/tickets/ticket/attachments"]) {
              await checklistDesktop.request("read", {path, validator:""});
            }
            const routes = ["media/r/i/t/ref","icon/pic","tickets/ticket/attachments/a/preview","tickets/ticket/attachments/a/original"];
            return await Promise.all(routes.map(async route => {
              const image = new Image();
              image.src = "/v1/web/projects/p1_70/" + route + "?object_version=1&sha256=" + digest;
              await image.decode();
              return image.naturalWidth;
            }));
            """, arguments: ["digest": Fixture.pixel.sha256], contentWorld: .page) as? [Int]
        XCTAssertEqual(files, [1, 1, 1, 1])
        let path = "/v1/web/projects/p1_70/media/r/i/t/ref?object_version=1&sha256=" + Fixture.pixel.sha256
        let handle = try await host.scheme.files.open(XCTUnwrap(URL(string: path, relativeTo: WebBundle.start)?.absoluteURL))
        let event = Data(#"{"event_id":"private","project_id":"p","kind":"grant_revoked"}"#.utf8)
        var failure: DesktopFailure?
        host.onFailure = { failure = $0 }
        host.stream.receive([try JSONDecoder().decode(ResourceInvalidation.self, from: event)], reset: false)
        XCTAssertEqual(failure, .revoked)
        XCTAssertThrowsError(try host.scheme.files.asset(handle))
        XCTAssertTrue(page.isHidden)
    }

    @MainActor
    func testSelectionAndBackWithSemanticControls() async throws {
        let (host, page) = try start(Fixture())
        defer { host.close() }
        _ = try await projectBounds(page)
        XCTAssertEqual(page.accessibilityLabel(), "Media review, read only")
        let commands = PageCommands()
        commands.page = page
        page.pageZoom = 1.2
        XCTAssertEqual(page.pageZoom, 1.2, accuracy: 0.001)
        let button = "document.querySelector('.take-head button')"
        try await wait(button + ".innerText === 'First take'", in: page)
        _ = try await page.evaluateJavaScript(button + ".click()")
        try await wait("document.querySelector('#shell').dataset.view === 'detail'", in: page)
        let until = ContinuousClock.now + .seconds(2)
        while host.selection != "i", ContinuousClock.now < until { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(host.selection, "i")
        commands.back()
        try await wait("document.querySelector('#shell').dataset.view !== 'detail'", in: page)
        XCTAssertEqual(host.selection, "i")
    }

    @MainActor
    func testPageControlsSecurityAndAppearance() async throws {
        let fixture = Fixture()
        let (host, page) = try start(fixture)
        defer { host.close() }
        _ = try await projectBounds(page)
        page.appearance = NSAppearance(named: .darkAqua)
        try await wait("matchMedia('(prefers-color-scheme: dark)').matches", in: page)
        let evidence = try await page.callAsyncJavaScript("""
            const errors = [];
            try { await fetch("https://blocked.invalid/"); } catch { errors.push("blocked"); }
            const inline = document.createElement("script");
            inline.textContent = "globalThis.injection = true";
            document.body.append(inline);
            return [errors.length === 1, !globalThis.injection, isSecureContext, __checklistHost.version === 1,
              document.querySelector("select[aria-label=Options]") === null,
              matchMedia("(prefers-reduced-motion: reduce)").matches,
              window.open("https://blocked.invalid/") === null];
            """, contentWorld: .page) as? [Bool]
        XCTAssertEqual(evidence, [true, true, true, true, true, NSWorkspace.shared.accessibilityDisplayShouldReduceMotion, true])
        var sheet: MediaSheet?
        host.sheet = { sheet = $0 }
        _ = try await page.callAsyncJavaScript("await __checklistHost.request('round_sheet', {project_id:'p',sheet:'review_types',round_id:null,item_id:null})",
                                              contentWorld: .page)
        XCTAssertEqual(sheet, .reviewTypes)
        let commands = PageCommands()
        commands.page = page
        commands.find()
        XCTAssertTrue(commands.finding)
        commands.query = "First take"
        commands.next()
        let initialReads = await fixture.lists
        commands.refresh()
        let end = ContinuousClock.now + .seconds(4)
        while await fixture.lists == initialReads, ContinuousClock.now < end { try await Task.sleep(for: .milliseconds(50)) }
        let count = await fixture.lists
        XCTAssertGreaterThan(count, initialReads)
        XCTAssertFalse(host.closed)
    }

    @MainActor
    func testMissingOrChangedFilesAndStartupDeadline() async throws {
        let bundle = try builtPage()
        let pin = try Data(contentsOf: bundle.root.appendingPathComponent("asset-manifest.json")).sha256
        let project = DesktopProject(id: "p", name: "Test")
        let missing = WebBundle(root: bundle.root.appendingPathComponent("not-a-webapp"))
        for (input, digest) in [(missing, pin), (bundle, "bad"), (bundle, pin)] {
            let host = DesktopHost(bundle: input, project: project, fetch: { _ in
                try await Task.sleep(for: .seconds(10))
                throw WatchIssue.missing
            }, load: { _, _ in throw WatchIssue.denied })
            var reason: DesktopFailure?
            host.onFailure = { reason = $0 }
            let page = host.start(pin: digest, timeout: .milliseconds(50))
            try await Task.sleep(for: .milliseconds(150))
            XCTAssertEqual(reason, page == nil ? .assets : .timeout)
            XCTAssertTrue(host.closed)
            XCTAssertNil(host.page)
        }
    }

    @MainActor
    func testHandshakeRefusalAndNavigationAreClosed() async throws {
        let (host, page) = try start(Fixture())
        defer { host.close() }
        _ = try await projectBounds(page)
        var reason: DesktopFailure?
        host.onFailure = { reason = $0 }
        _ = try await page.evaluateJavaScript("location.assign('https://blocked.invalid/');true")
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(page.url?.host, "localhost")
        _ = try? await page.callAsyncJavaScript("await checklistDesktop.request('failed')", contentWorld: .page)
        XCTAssertEqual(reason, .handshake)
        XCTAssertTrue(host.closed)
    }

}

extension WebPageTests {
    @MainActor
    func testWebKitLoadsMovieThroughVerifiedRangeHandler() async throws {
        let movie = FileManager.default.temporaryDirectory.appending(path: "desktop-test-\(UUID()).mp4")
        defer { DesktopTestMovie.retire(movie) }
        try await DesktopTestMovie.write(movie, proRes: false)
        let bytes = try Data(contentsOf: movie)
        let (host, page) = try start(Fixture(media: bytes, filename: "take.mp4"))
        defer { host.close() }
        let window = MovieWindow(contentRect: page.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        defer { window.orderOut(nil); window.close() }
        try window.host(page)
        let inspect = host.scheme.trace
        var ranges = [String]()
        host.scheme.trace = { response, data in
            inspect(response, data)
            if response.statusCode == 206, let range = response.value(forHTTPHeaderField: "Content-Range") {
                ranges.append(range)
            }
        }
        _ = try await projectBounds(page)
        let result = try await page.callAsyncJavaScript("""
            const video = document.createElement("video");
            video.muted = true;
            document.body.appendChild(video);
            video.preload = "auto";
            const read = new Promise(resolve => {
              video.onloadeddata = () => resolve([video.videoWidth,video.videoHeight]);
              video.onerror = () => resolve([]);
              setTimeout(() => resolve([]), 5000);
            });
            video.src = "/v1/web/projects/p1_70/media/r/i/t/ref?object_version=1&sha256=" + digest;
            video.load();
            void video.play().catch(() => {});
            return await read;
            """, arguments: ["digest": bytes.sha256], contentWorld: .page) as? [Int]
        XCTAssertEqual(result, [64, 64])
        XCTAssertFalse(ranges.isEmpty)
    }

    @MainActor
    func testTenQuietMinutesRenewTheRealPageDeadline() async throws {
        let fixture = Fixture()
        let (host, page) = try start(fixture)
        let window = try liveWindow(page)
        defer { host.close(); window.close() }
        _ = try await projectBounds(page)
        try await waitForSubscription(host)
        _ = try await page.evaluateJavaScript("""
            window.renewals = 0;
            const schedule = window.setTimeout;
            window.setTimeout = (fn, ms, ...rest) => {
              if (ms === 35000) window.renewals++;
              return schedule(fn, ms, ...rest);
            };
            true
            """)
        let initialReads = await fixture.lists
        let beats = 600 / DesktopStream.interval
        for _ in 0..<beats { host.stream.heartbeat() }
        try await wait("window.renewals === " + String(beats), in: page)
        XCTAssertTrue(host.stream.subscribed)
        XCTAssertEqual(host.stream.sequence, 0)
        let reads = await fixture.lists
        XCTAssertEqual(reads, initialReads)
    }

    @MainActor
    func testEditingRespondersAndWindowClose() async throws {
        let (host, page) = try start(Fixture())
        defer { host.close() }
        _ = try await projectBounds(page)
        let window = NSWindow(contentRect: page.bounds, styleMask: [.closable, .titled], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        window.contentView = page
        XCTAssertTrue(window.makeFirstResponder(page))
        let responder = try XCTUnwrap(window.firstResponder)
        for action in ["copy:", "paste:"] {
            XCTAssertTrue(responder.responds(to: NSSelectorFromString(action)), action)
        }
        XCTAssertTrue(window.responds(to: #selector(NSWindow.performClose(_:))))
        window.performClose(nil)
        XCTAssertFalse(window.isVisible)
    }

    @MainActor
    func projectBounds(_ page: WKWebView) async throws -> CGRect {
        let deadline = ContinuousClock.now + .seconds(10)
        let script = """
            (() => {
              const label = document.querySelector('#main-heading');
              if (!label?.innerText.includes('Painted project') || !document.querySelector('#list .take-card')) return null;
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
