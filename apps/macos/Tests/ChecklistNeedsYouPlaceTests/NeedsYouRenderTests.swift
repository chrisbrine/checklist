@testable import ChecklistNeedsYou
@testable import ChecklistTestFixtures
import AppKit
import ImageIO
import SwiftUI
import UniformTypeIdentifiers
import XCTest
@testable import ChecklistOwner
import ChecklistStyle
@testable import ChecklistTransport

@MainActor
final class NeedsYouRenderTests: XCTestCase {
    func testRequestInstructionsReadNestedFormExplanation() throws {
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        var data = requestRow(withReview: false)
        data["spec"] = ["questions": [], "explanation": "Keep this instruction with the questions."]
        let request = try OwnerRequest(entry: entry, request: wire(data), review: .null)
        XCTAssertEqual(request.instructions, "Keep this instruction with the questions.")
    }

    func testEvidenceComparisonRender() throws {
        let environment = ProcessInfo.processInfo.environment
        guard environment["CHECKLIST_P2_RENDER"] == "1",
              let path = environment["CHECKLIST_NEEDS_YOU_EVIDENCE"] else {
            throw XCTSkip("Set the P2 fixture environment to render the image comparison.")
        }
        let folder = URL(fileURLWithPath: path, isDirectory: true)
        let originals = ["previous.gif", "current.gif"].map { folder.appendingPathComponent($0) }
        let player = try XCTUnwrap(EvidenceFramePreview.comparison(originals))
        for mode in [ColorScheme.light, .dark] {
            let scene = evidenceComparisonScene(player).environment(\.colorScheme, mode)
            let image = try snapshot(scene, size: CGSize(width: 1280, height: 800), mode: mode, settle: true)
            let appearance = mode == .light ? "light" : "dark"
            XCTAssertEqual(image.width, 1280)
            XCTAssertEqual(image.height, 800)
            try write(image, to: folder.appendingPathComponent("restored-evidence-comparison-\(appearance)-1280x800.png"))
        }
    }

    private func evidenceComparisonScene(_ player: AnyView) -> some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            comparisonHeader
            player
        }
        .padding(Spacing.page)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(.background)
    }

    private var comparisonHeader: some View {
        HStack {
            heading("Compare originals")
            Spacer()
            Button("Done") {}
        }
    }

    @MainActor private func snapshot<Content: View>(
        _ content: Content, size: CGSize, mode: ColorScheme, settle: Bool = false
    ) throws -> CGImage {
        // ImageRenderer cannot directly draw AppKit-backed controls. Capture them in an
        // unordered hosting window before rendering the complete SwiftUI image.
        let bounds = CGRect(origin: .zero, size: size)
        let host = NSHostingView(rootView: content.frame(width: size.width, height: size.height))
        let window = NSWindow(contentRect: bounds, styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: mode == .light ? .aqua : .darkAqua)
        window.contentView = host
        defer { window.contentView = nil; window.close() }
        host.frame = bounds
        host.layoutSubtreeIfNeeded()
        if settle {
            RunLoop.current.run(until: Date().addingTimeInterval(0.15))
            host.layoutSubtreeIfNeeded()
        }
        let bitmap = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: bounds))
        host.cacheDisplay(in: bounds, to: bitmap)
        let pixels = try XCTUnwrap(bitmap.cgImage)
        let renderer = ImageRenderer(content: Image(decorative: pixels, scale: CGFloat(pixels.width) / size.width)
            .frame(width: size.width, height: size.height))
        renderer.scale = 1
        return try XCTUnwrap(renderer.cgImage)
    }

    private func write(_ image: CGImage, to url: URL) throws {
        let destination = try XCTUnwrap(CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString,
                                                                       1, nil))
        CGImageDestinationAddImage(destination, image, nil)
        XCTAssertTrue(CGImageDestinationFinalize(destination), url.lastPathComponent)
    }
}
