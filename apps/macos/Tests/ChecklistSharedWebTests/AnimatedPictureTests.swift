import AppKit
import ChecklistTestViews
import WebKit
import XCTest
@testable import ChecklistSharedWeb

/// CL-860: the page offers a GIF as a download in a browser. In the app WebKit draws and moves it on the card.
extension WebPageTests {
    /// One pixel, red and then blue, a fifth of a second each.
    private static let flame = Data(base64Encoded: """
        R0lGODlhAQABAIAAAP8AAAAA/yH/C05FVFNDQVBFMi4wAwEAAAAh+QQEFAAAACwAAAAAAQABAAACAkQBACH5BAQU
        AAAALAAAAAABAAEAAAICTAEAOw==
        """, options: .ignoreUnknownCharacters)!

    func testOnlyARealGifIsServedAsOne() throws {
        for version in ["GIF87a", "GIF89a"] {
            XCTAssertEqual(VerifiedAsset.mediaType(Data((version + "rest").utf8)), "image/gif")
        }
        for other in ["GIF88a", "gif89a", "GIF8", "", "<svg>GIF89a"] {
            XCTAssertEqual(VerifiedAsset.mediaType(Data(other.utf8)), "application/octet-stream", other)
        }
        XCTAssertEqual(VerifiedAsset.mediaType(Self.flame), "image/gif")
    }

    @MainActor
    func testAGifMovesOnTheCardOfAWholeRound() async throws {
        let service = try RoundService(picture: Self.flame, filename: "flame.gif"), bundle = try builtPage()
        try XCTSkipIf(!service.replies.isEmpty, "The captured replies have no GIF")
        let host = DesktopHost(bundle: bundle, project: service.project, fetch: { try await service.read($0) }) { key, size in
            try VerifiedAsset(key: key, version: 1, expectedSize: size ?? 0, bytes: Self.flame)
        }
        host.onFailure = { XCTFail($0.rawValue) }
        defer { host.close() }
        let pin = try Data(contentsOf: bundle.root.appending(path: "asset-manifest.json")).sha256
        let page = try XCTUnwrap(host.start(pin: pin))
        page.frame = CGRect(x: 0, y: 0, width: 1100, height: 740)
        let window = MovieWindow(contentRect: page.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        defer { window.orderOut(nil); window.close() }
        try window.host(page)
        try await wait("document.querySelector('.card img')?.naturalWidth === 1", in: page)
        let faults = try await page.evaluateJavaScript("document.querySelectorAll('.take-fault').length")
        XCTAssertEqual(faults as? Int, 0)
        let address = try await page.evaluateJavaScript("document.querySelector('.card img').getAttribute('src')")
        XCTAssertFalse(try XCTUnwrap(address as? String).contains("download"))
        let seen = try await colors(of: ".card .take-screen", in: page)
        print("GIF on the card: \(seen.sorted())")
        XCTAssertEqual(seen, ["red", "blue"])
    }

    /// What the painted page shows in the middle of an element over two seconds.
    @MainActor
    private func colors(of selector: String, in page: WKWebView) async throws -> Set<String> {
        let middle = try await page.callAsyncJavaScript("""
            const {left, top, width, height} = document.querySelector(selector).getBoundingClientRect();
            return [left + width / 2, top + height / 2];
            """, arguments: ["selector": selector], contentWorld: .page) as? [Double] ?? []
        guard middle.count == 2 else { return [] }
        var seen = Set<String>()
        let end = ContinuousClock.now + .seconds(2)
        while ContinuousClock.now < end, seen.count < 2 {
            let image = try await page.takeSnapshot(configuration: nil)
            let bitmap = try NSBitmapImageRep(data: XCTUnwrap(image.tiffRepresentation)), scale = Double(bitmap?.pixelsWide ?? 0) / page.bounds.width
            let color = bitmap?.colorAt(x: Int(middle[0] * scale), y: Int(middle[1] * scale))?.usingColorSpace(.sRGB)
            if let color { seen.insert(color.redComponent > 0.6 ? "red" : color.blueComponent > 0.6 ? "blue" : "\(color)") }
            try await Task.sleep(for: .milliseconds(60))
        }
        return seen
    }
}
