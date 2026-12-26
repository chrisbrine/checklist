import AppKit
import SwiftUI
import XCTest
import ChecklistTestViews
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTransport
@testable import ChecklistTestFixtures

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
}
