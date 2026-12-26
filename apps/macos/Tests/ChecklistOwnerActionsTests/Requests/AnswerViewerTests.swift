import AppKit
import ImageIO
import UniformTypeIdentifiers
import SwiftUI
import XCTest
import ChecklistTestViews
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTransport
@testable import ChecklistTestFixtures
@testable import ChecklistTrustedControls

@MainActor
final class AnswerViewerTests: XCTestCase {
    private func fixture() throws -> URL {
        let home = FileManager.default.homeDirectoryForCurrentUser
        let root = home.appending(path: "Library/Caches/ChecklistBuild/viewer-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        return root
    }

    private func trash(_ url: URL) {
        let trash = FileManager.default.homeDirectoryForCurrentUser.appending(path: ".Trash/" + url.lastPathComponent)
        try? FileManager.default.moveItem(at: url, to: trash)
    }

    func testNativeDrawingBeginsOnlyAfterActualPicturePDFOrTextDrawing() throws {
        let root = try fixture()
        defer { trash(root) }
        let label = NSTextField(labelWithString: "Only this page")
        label.frame = CGRect(x: 0, y: 0, width: 340, height: 260)
        let page = label.dataWithPDF(inside: label.bounds)
        let sample = HostedView(Color.blue, size: CGSize(width: 400, height: 300))
        defer { sample.close() }
        let image = try NSBitmapImageRep(cgImage: sample.image())
        let bytes = try XCTUnwrap(image.representation(using: .png, properties: [:]))
        let targets = ["sample.pdf": page, "sample.png": bytes, "sample.txt": Data("First line\nSecond".utf8)]
        for (name, bytes) in targets {
            let url = root.appending(path: name)
            try bytes.write(to: url)
            let content = try InspectionContent(url, name: name)
            XCTAssertFalse(content.witness.drawn)
            let view = HostedView(InspectionDrawing(content: content))
            _ = try view.image()
            XCTAssertTrue(content.witness.drawn, name)
            XCTAssertFalse(content.observe(nil), "A removed view cannot earn credit")
            XCTAssertFalse(content.witness.drawn)
            view.close()
        }
    }

    func testBrokenEmptyOrUnknownOriginalNeverGivesAutomaticCredit() throws {
        let root = try fixture()
        defer { trash(root) }
        let url = root.appending(path: "sample")
        let empty = root.appending(path: "empty.png")
        try Data().write(to: empty)
        XCTAssertThrowsError(try InspectionContent(empty, name: "empty.png"))
        try Data([255, 10, 1, 0, 2]).write(to: url)
        for name in ["broken.png", "broken.pdf", "broken.txt"] {
            XCTAssertThrowsError(try InspectionContent(url, name: name), name)
        }
        XCTAssertThrowsError(try InspectionContent(url, name: "other.zip", bytes: 6))
        XCTAssertEqual(try InspectionContent(url, name: "other.zip").kind, .quickLook)
    }

    func testPageLookAndAnOldPresentationGiveNoCredit() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let form = try OwnerRequest(entry: reviewEntry(), request: wire(requestRow()), review: wire(reviewContext()))
            let desk = RequestDesk.of(fixture.client, RequestTarget(form.entry))
            try await desk.install(form, for: scope)
            desk.look(at: [1])
            XCTAssertNil(desk.viewing)
            desk.look(at: [0, 0])
            XCTAssertNil(desk.viewing)
            desk.look(at: [0])
            let original = try XCTUnwrap(desk.viewing)
            XCTAssertTrue(desk.inspected.isEmpty)
            XCTAssertEqual(original.files, form.evidence)
            desk.invalidate()
            XCTAssertNil(desk.viewing)
            XCTAssertNotEqual(desk.presentation, original.presentation)
            desk.look(at: [0])
            XCTAssertNil(desk.viewing)
            XCTAssertTrue(desk.inspected.isEmpty)
        }
    }

    func testOpeningAFileKeepsTheStripInTheWindowAndEscapeReturnsToLook() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/queries/attachment_read" else { return false }
            reply.json(404, ["error": ["code": "NOT_FOUND"]])
            return true
        }
        try await fixture.withSession { scope in
            let form = try OwnerRequest(entry: reviewEntry(), request: wire(requestRow()), review: wire(reviewContext()))
            let desk = RequestDesk.of(fixture.client, RequestTarget(form.entry))
            try await desk.install(form, for: scope)
            let session = AnswerSession(desk: desk)
            let host = HostedView(AnswerStrip(session: session))
            defer { host.close() }
            desk.look(at: [0])
            try await Task.sleep(for: .milliseconds(250))
            _ = try host.image()
            let look = try XCTUnwrap(host.views(DecisionButton.self).first { $0.key == "look" })
            XCTAssertNil(look.window?.attachedSheet)
            XCTAssertTrue(look.hit)
            XCTAssertNotNil(desk.viewing)
            let event = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 1,
                                                       windowNumber: look.window?.windowNumber ?? 0, context: nil,
                                                       characters: "", charactersIgnoringModifiers: "", isARepeat: false, keyCode: 53))
            XCTAssertTrue(session.gate.handleKey(event))
            XCTAssertNil(desk.viewing)
            XCTAssertTrue(look.window?.firstResponder === look)
            XCTAssertTrue(desk.inspected.isEmpty)
        }
    }

    func testCompleteTextAndFormatDetection() throws {
        let root = try fixture()
        defer { trash(root) }
        let long = String(repeating: "a", count: 65535) + "é at the end"
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='240' height='200'><rect width='240' height='200' fill='red'/></svg>"
        for (name, bytes) in [("split.txt", Data(long.utf8)), ("latin.txt", Data([99, 97, 102, 233])),
                              ("mark.svg", Data(svg.utf8)), ("source.ts", Data("const flag = true".utf8))] {
            let file = root.appending(path: name)
            try bytes.write(to: file)
            let content = try? InspectionContent(file, name: name)
            XCTAssertNotNil(content, name)
            switch name {
            case "split.txt": XCTAssertTrue(content?.text == long)
            case "latin.txt": XCTAssertEqual(content?.text, "café")
            case "source.ts": XCTAssertEqual(content?.kind, .text)
            default: XCTAssertEqual(content?.kind, .image)
            }
        }
    }

    func testFullPDFAndTextAreScrollableAndDrawTheEnd() throws {
        let root = try fixture()
        defer { trash(root) }
        let lines = (1...400).map { "Line \($0)" }.joined(separator: "\n")
        for (name, bytes) in [("long.txt", Data(lines.utf8)), ("two.pdf", try pages())] {
            let file = root.appending(path: name)
            try bytes.write(to: file)
            let content = try InspectionContent(file, name: name)
            for scheme in [ColorScheme.light, .dark] {
                let host = HostedView(InspectionDrawing(content: content), size: CGSize(width: 640, height: 360), mode: scheme)
                defer { host.close() }
                try picture(host, "viewer-\(name)-start-\(scheme)")
                XCTAssertTrue(content.witness.drawn)
                guard let scroll = host.views(NSScrollView.self).first, let doc = scroll.documentView else {
                    XCTFail("Missing the rest of \(name)")
                    continue
                }
                XCTAssertGreaterThan(doc.frame.height, 2 * scroll.contentSize.height)
                doc.scrollToVisible(CGRect(x: 0, y: doc.bounds.height - 4, width: 2, height: 4))
                try picture(host, "viewer-\(name)-end-\(scheme)")
                XCTAssertGreaterThan(doc.visibleRect.minY, 0)
                XCTAssertEqual(doc.visibleRect.maxY, doc.bounds.maxY, accuracy: 2)
            }
        }
    }

    private func pages() throws -> Data {
        let data = NSMutableData()
        var page = CGRect(x: 0, y: 0, width: 600, height: 800)
        let sink = try XCTUnwrap(CGDataConsumer(data: data))
        let context = try XCTUnwrap(CGContext(consumer: sink, mediaBox: &page, nil))
        for shade in [CGFloat(0.15), 0.75] {
            context.beginPDFPage(nil)
            context.setFillColor(gray: shade, alpha: 1)
            context.fill(page.insetBy(dx: 40, dy: 40))
            context.endPDFPage()
        }
        context.closePDF()
        return data as Data
    }

    func testAnimatedOriginalUsesAnAnimatingNativeImageView() throws {
        let root = try fixture()
        defer { trash(root) }
        let url = root.appending(path: "frames.gif")
        let output = try XCTUnwrap(CGImageDestinationCreateWithURL(url as CFURL, UTType.gif.identifier as CFString, 2, nil))
        for color in [Color.blue, .green] {
            let sample = HostedView(color, size: CGSize(width: 260, height: 210))
            defer { sample.close() }
            CGImageDestinationAddImage(output, try sample.image(), nil)
        }
        XCTAssertTrue(CGImageDestinationFinalize(output))
        let content = try InspectionContent(url, name: "frames.gif")
        let host = HostedView(InspectionDrawing(content: content))
        defer { host.close() }
        try picture(host, "viewer-animation")
        XCTAssertTrue(host.views(NSImageView.self).contains(where: \.animates))
        XCTAssertTrue(content.witness.drawn)
    }

    private func picture(_ host: HostedView, _ name: String) throws {
        let image = try host.image()
        if let folder = ProcessInfo.processInfo.environment["CHECKLIST_STRIP_EVIDENCE"] {
            let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])
            try XCTUnwrap(png).write(to: URL(fileURLWithPath: folder).appending(path: name + ".png"))
        }
    }
}
