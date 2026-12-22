import Quartz
import SwiftUI
import XCTest
@testable import ChecklistStyle

/// CL-816: Quick Look aborts the process when a closed preview is closed again. A window closes its own preview by
/// default, and SwiftUI then removes it. Each test leaves an open preview another way, early and late in its loading.
@MainActor
final class QuickLookCloseTests: XCTestCase {
    private var files: [URL] = []

    override func setUp() async throws {
        let folder = FileManager.default.temporaryDirectory.appending(path: "quick-look-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        files = ["one.txt", "two.txt"].map { folder.appending(path: $0) }
        for file in files { try Data(file.lastPathComponent.utf8).write(to: file) }
    }

    override func tearDown() async throws {
        try files.first.map { try FileManager.default.removeItem(at: $0.deletingLastPathComponent()) }
    }

    func testClosingTheWindowEmptiesThePreviewAndSurvivesItsRemoval() async throws {
        try await repeated { scene, state in
            let preview = try await scene.openPreview()
            scene.window.close()
            XCTAssertNil(preview.view?.previewItem, "An item left in a closed window goes on playing")
            state.inline = false
            try await scene.wait("the preview's release") { preview.view == nil }
        }
    }

    func testAClosedWindowThatKeepsItsPreviewStaysEmpty() async throws {
        weak var released: QLPreviewView?
        try await repeated { scene, state in
            released = try await scene.openPreview().view
            scene.window.close()
            state.disabled = true
            try await Task.sleep(for: .milliseconds(50))
            XCTAssertNil(released?.previewItem, "A closed window that SwiftUI keeps must not play again")
        }
        XCTAssertNil(released)
    }

    func testClosingASheetEmptiesItsPreviewAndKeepsTheOneBelow() async throws {
        try await repeated { scene, state in
            let below = try await scene.openPreview()
            for _ in 0..<2 {
                state.sheet = true
                try await scene.wait("the sheet's preview") { scene.shownURLs.count == 2 }
                try await Task.sleep(for: scene.delay)
                let above = WeakPreview(try XCTUnwrap(scene.previews.last))
                state.sheet = false
                try await scene.wait("the sheet's end") { scene.window.sheets.isEmpty }
                XCTAssertNil(above.view?.previewItem, "SwiftUI keeps a dismissed sheet, so its item would go on playing")
                XCTAssertNotNil(below.view?.previewItem)
            }
        }
    }

    func testClosingTheWindowUnderAnOpenSheet() async throws {
        try await repeated { scene, state in
            state.inline = false
            state.sheet = true
            _ = try await scene.openPreview()
            scene.window.close()
        }
    }

    func testSwitchingTheOriginalReleasesTheEarlierPreview() async throws {
        try await repeated { scene, state in
            for file in [1, 0, 1] {
                let earlier = try await scene.openPreview()
                state.url = self.files[file]
                try await scene.wait("the other original") { scene.shownURLs == [self.files[file]] }
                try await scene.wait("the earlier preview's release") { earlier.view == nil }
            }
        }
    }

    func testLeavingTheViewReleasesThePreview() async throws {
        try await repeated { scene, state in
            for _ in 0..<3 {
                state.inline = true
                let preview = try await scene.openPreview()
                state.inline = false
                try await scene.wait("the preview's release") { preview.view == nil }
            }
        }
    }

    /// Runs a case before Quick Look starts loading, while it loads and after it has loaded.
    private func repeated(_ test: (PreviewScene, PreviewState) async throws -> Void) async throws {
        for delay in [0, 30, 120, 400, 0, 30] {
            let state = PreviewState(url: files[0])
            let scene = PreviewScene(state, delay: .milliseconds(delay))
            try await test(scene, state)
            scene.window.close()
            scene.window.contentView = nil
        }
        try await Task.sleep(for: .milliseconds(200))
    }
}

@MainActor @Observable
private final class PreviewState {
    var url: URL
    var inline = true
    var sheet = false
    var disabled = false

    init(url: URL) { self.url = url }
}

@MainActor
private final class WeakPreview {
    weak var view: QLPreviewView?
    init(_ view: QLPreviewView) { self.view = view }
}

/// A transparent window, because a sheet needs an ordered one.
@MainActor
private final class PreviewScene {
    let window: NSWindow
    let delay: Duration

    init(_ state: PreviewState, delay: Duration) {
        _ = NSApplication.shared
        self.delay = delay
        let bounds = NSRect(x: 0, y: 0, width: 420, height: 320)
        window = NSWindow(contentRect: bounds, styleMask: [.titled, .closable], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        Transparent.hide(window)
        window.contentView = NSHostingView(rootView: PreviewSurface(state: state))
        window.orderBack(nil)
    }

    var previews: [QLPreviewView] { ([window] + window.sheets).flatMap { Self.previews(in: $0.contentView) } }
    var shownURLs: [URL] { previews.compactMap { $0.previewItem?.previewItemURL } }

    func openPreview() async throws -> WeakPreview {
        try await wait("an open preview") { shownURLs.count == 1 }
        try await Task.sleep(for: delay)
        return WeakPreview(try XCTUnwrap(previews.first))
    }

    func wait(_ state: String, until done: () -> Bool, line: UInt = #line) async throws {
        let deadline = ContinuousClock.now + .seconds(6)
        while !autoreleasepool(invoking: done) {
            guard ContinuousClock.now < deadline else { return XCTFail("Timed out waiting for \(state)", line: line) }
            try await Task.sleep(for: .milliseconds(10))
        }
    }

    private static func previews(in view: NSView?) -> [QLPreviewView] {
        guard let view else { return [] }
        return (view as? QLPreviewView).map { [$0] } ?? view.subviews.flatMap(previews)
    }
}

private struct PreviewSurface: View {
    @Bindable var state: PreviewState

    var body: some View {
        VStack {
            Text("Fixture")
            if state.inline { EvidenceQuickLook(url: state.url).id(state.url) }
        }
        .frame(width: 420, height: 320)
        .disabled(state.disabled)
        .sheet(isPresented: $state.sheet) {
            EvidenceQuickLook(url: state.url).frame(width: 300, height: 200).background(Transparent())
        }
    }
}

/// Makes the window that holds it invisible before it appears.
private struct Transparent: NSViewRepresentable {
    @MainActor static func hide(_ window: NSWindow?) {
        window?.alphaValue = 0
        window?.ignoresMouseEvents = true
    }

    final class Marker: NSView {
        override func viewWillMove(toWindow window: NSWindow?) { Transparent.hide(window) }
    }

    func makeNSView(context: Context) -> Marker { Marker() }
    func updateNSView(_ view: Marker, context: Context) {}
}
