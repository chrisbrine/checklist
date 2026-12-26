import AppKit
import ChecklistStyle
import ChecklistTestViews
import SwiftUI
import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
@testable import ChecklistTrustedControls

@MainActor
final class AnswerRenderTests: XCTestCase {
    struct Example {
        let count: Int
        let length: Int
        var long = false
        var stress = false
        var name: String { stress ? "wide" : long ? "long" : "\(count)" }

        func request() throws -> OwnerRequest {
            let title = stress ? String(repeating: "W", count: 3999) + "!" : "Which release date?"
            let question = long ? String(repeating: "Is Friday all right? ", count: 191).prefix(3999) + "?" : title
            let options = (1...count).map { index in
                let phrase = stress ? "W" : "Friday 8 January in the afternoon, after everyone has reviewed the change. "
                let label = String(String(repeating: phrase, count: length).prefix(length - 2))
                return ["id": "choice-\(index)", "label": label + " \(index)"]
            }
            var row = requestRow(withReview: false)
            row["questions"] = [["id": "q", "prompt": String(question), "type": "choice", "options": options]]
            row["title"] = title
            row["file_requests"] = []
            let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
            return try OwnerRequest(entry: entry, request: wire(row), review: .null)
        }
    }

    func testHeightsAndKeyboardTargets() async throws {
        let folder = ProcessInfo.processInfo.environment["CHECKLIST_STRIP_EVIDENCE"]
        let samples = [Example(count: 2, length: 20), .init(count: 4, length: 30), .init(count: 8, length: 60),
                       .init(count: 8, length: 60, long: true), .init(count: 8, length: 60, long: true, stress: true)]
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            for sample in samples {
                let form = try sample.request()
                let desk = RequestDesk.of(fixture.client, RequestTarget(form.entry))
                try await desk.install(form, for: scope)
                try await matrix(AnswerSession(desk: desk), form, sample, folder)
            }
        }
    }

    private func matrix(_ session: AnswerSession, _ form: OwnerRequest, _ sample: Example, _ folder: String?) async throws {
        let scene = AnswerScene(session, form)
        XCTAssertEqual(scene.options.count, sample.count)
        let sizes = [CGSize(width: 900, height: 598), CGSize(width: 1280, height: 808)]
        for size in sizes {
            for scale in [CGFloat(1), 1.8] {
                let low = AnswerLayout(scene, size: size, scale: scale, open: false, draft: session.desk.draft)
                XCTAssertLessThanOrEqual(low.height, 0.4 * size.height)
                XCTAssertEqual(scene.destination(opener: low.opener), "title")
                if sample.long { XCTAssertTrue(low.opener); XCTAssertEqual(low.more, "More question text") }
                let name = "\(sample.name)-\(Int(size.width))-\(Int(scale * 100))"
                if let folder { try await capture(session, size, scale, name, folder) }
            }
        }
    }

    private func capture(_ session: AnswerSession, _ size: CGSize, _ scale: CGFloat, _ name: String, _ folder: String) async throws {
        let form = try XCTUnwrap(session.desk.request)
        let scene = AnswerScene(session, form)
        let low = AnswerLayout(scene, size: size, scale: scale, open: false, draft: session.desk.draft)
        for mode in [ColorScheme.light, .dark] {
            for open in low.opener ? [false, true] : [false] {
                let session = AnswerSession(desk: session.desk)
                session.expanded = open
                let view = VStack(spacing: 0) {
                    Color(nsColor: .underPageBackgroundColor).frame(minHeight: 0)
                    AnswerStrip(session: session)
                }.environment(\.checklistTextScale, scale).environment(\.colorScheme, mode)
                let host = HostedView(view, size: size, mode: mode)
                defer { host.close() }
                try await Task.sleep(for: .milliseconds(125))
                let image = try host.image()
                let path = "\(name)-\(mode)-\(open ? "open" : "low")"
                try check(host, path: path, hidden: !open && low.opener, count: scene.options.count)
                try save(image, path, folder)
                if open && scene.form.heading.utf8.count == 4000 {
                    try await captureLast(host, path, folder)
                }
            }
        }
        session.expanded = false
    }

    private func save(_ image: CGImage, _ path: String, _ folder: String) throws {
        let file = URL(fileURLWithPath: folder).appending(path: path + ".png")
        let pixels = NSBitmapImageRep(cgImage: image)
        try XCTUnwrap(pixels.representation(using: .png, properties: [:])).write(to: file)
    }

    private func captureLast(_ host: HostedView, _ path: String, _ folder: String) async throws {
        try await Task.sleep(for: .milliseconds(125))
        let last = try XCTUnwrap(host.views(DecisionButton.self).first { $0.key == "8" })
        XCTAssertTrue(last.visibleRect.contains(last.bounds), path)
        try save(host.image(), path + "-options", folder)
    }

    private func check(_ host: HostedView, path: String, hidden: Bool, count: Int) throws {
        let buttons = host.views(DecisionButton.self)
        let heading = try XCTUnwrap(buttons.first { $0.key == "title" }, path)
        let options = buttons.filter { Int($0.key) != nil }
        XCTAssertEqual(options.count, hidden ? 0 : count, path)
        let heights = options.map { Int($0.bounds.height) }
        let y = Int(host.place(heading).minY)
        let surface = try XCTUnwrap(heading.gate?.surface)
        print("STRIP \(path) headingY=\(y) optionHeights=\(heights) stripHeight=\(Int(surface.bounds.height))")
        if hidden { XCTAssertTrue(buttons.contains { $0.key == "open" && $0.hit }, path) }
        for option in options {
            if path.hasSuffix("-low") { XCTAssertTrue(option.hit, path) }
            XCTAssertTrue(option.accessibilityLabel()?.contains("of \(count)") == true)
            option.gate?.focus(option.key)
            XCTAssertTrue(option.window?.firstResponder === option)
        }
    }
}
