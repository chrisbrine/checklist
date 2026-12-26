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
final class AnswerIntegrationTests: XCTestCase {
    private nonisolated static func questions() -> [String: Any] {
        var row = requestRow(withReview: false)
        row["questions"] = (1...14).map { n -> [String: Any] in
            ["id": "q\(n)", "prompt": "Choose a time for visit \(n)", "type": "text", "required": n == 14]
        }
        row["file_requests"] = []
        return row
    }

    func testNativeNavigationAndMissingAnswerLink() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path.hasSuffix("/requests/request-1") else { return false }
            OwnerFixture.respond(reply, data: ["request": Self.questions()])
            return true
        }
        try await fixture.withSession { _ in
            let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
            var steps: [Int] = []
            let view = OwnerRequestView(entry: entry, client: fixture.client, move: { steps.append($0) }, didSend: { _ in })
            let host = HostedView(view)
            defer { host.close() }
            try await host.wait("the missing answer") { host.shows("Answer “Choose a time for visit 14”") }
            let title = try XCTUnwrap(host.views(DecisionButton.self).first { $0.key == "title" })
            let gate = try XCTUnwrap(title.gate)
            gate.neutral()
            for key in [UInt16(125), 126] {
                let event = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 1,
                                                           windowNumber: title.window?.windowNumber ?? 0, context: nil,
                                                           characters: "", charactersIgnoringModifiers: "", isARepeat: false, keyCode: key))
                XCTAssertTrue(gate.handleKey(event))
            }
            XCTAssertEqual(steps, [1, -1])
            let page = try XCTUnwrap(host.views(NSScrollView.self).max {
                ($0.documentView?.bounds.height ?? 0) < ($1.documentView?.bounds.height ?? 0)
            })
            try await host.press("Answer “Choose a time for visit 14”")
            try await host.wait("scroll to the unanswered field") { page.contentView.bounds.minY > 0 }
        }
    }

    func testCommandTextMatchesVisibleBytesAndPartialNamesTheMissingQuestion() throws {
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        var row = Self.questions()
        row["command"] = ["text": "run\u{202e} the check", "working_directory": "/example\u{2069}"]
        let form = try OwnerRequest(entry: entry, request: wire(row), review: .null)
        let command = try XCTUnwrap(form.commands.first)
        XCTAssertEqual(command["text"].string, "run the check")
        XCTAssertEqual(command["working_directory"].string, "/example")
        XCTAssertTrue(form.remaining(.init()).contains("Choose a time for visit 14"))
        XCTAssertFalse(form.remaining(.init()).contains("visit 1”"))
    }

    func testDetailInkClearsContrastInBothAppearances() throws {
        for dark in [false, true] {
            let ink = try XCTUnwrap(StripInk(dark: dark).detail.usingColorSpace(.sRGB))
            let background = dark ? NSColor(white: 0.18, alpha: 1) : NSColor(white: 0.94, alpha: 1)
            let surface = try XCTUnwrap(background.usingColorSpace(.sRGB))
            let ratio = (luminance(surface) + 0.05) / (luminance(ink) + 0.05)
            XCTAssertGreaterThanOrEqual(dark ? 1 / ratio : ratio, 4.5)
        }
    }

    private func luminance(_ value: NSColor) -> CGFloat {
        func channel(_ n: CGFloat) -> CGFloat { n <= 0.04045 ? n / 12.92 : pow((n + 0.055) / 1.055, 2.4) }
        return 0.2126 * channel(value.redComponent) + 0.7152 * channel(value.greenComponent) + 0.0722 * channel(value.blueComponent)
    }
}
