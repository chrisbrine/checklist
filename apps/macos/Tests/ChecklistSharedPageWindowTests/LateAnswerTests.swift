import AppKit
import ChecklistTestViews
import XCTest
@testable import ChecklistApp
@testable import ChecklistNeedsYou
@testable import ChecklistSharedWeb
@testable import ChecklistTransport
@testable import ChecklistTrustedControls

/// CL-1023: the reply to an answer can be late. By then the owner may type somewhere else, or in another request.
extension SharedPageWindowTests {
    private static let heading = "document.getElementById('detail-heading').textContent.trim()"

    /// Three requests, and the answer to the newest one is on its way. The reply comes with `goOn`.
    @MainActor
    private func sending(_ test: (Keyboard, NeedsYouNetwork) async throws -> Void) async throws {
        let network = NeedsYouNetwork(count: 3, isShort: true)
        try await needsYou(network) { window, _ in
            defer { network.replies.goOn() }
            let keyboard = Keyboard(window: window)
            try await openRequest(3, keyboard)
            try keyboard.begin(try XCTUnwrap(keyboard.field))
            try await keyboard.type("n")
            let send = { keyboard.views(DecisionButton.self).first { $0.key == "send" && $0.isEnabled } }
            try await window.wait("the button of the answer") { send() != nil }
            network.replies.hold()
            // A press on a button takes the keyboard first, and the strip accepts it only after a calm moment.
            XCTAssertTrue(window.window.makeFirstResponder(send()))
            try await Task.sleep(for: .milliseconds(600))
            XCTAssertEqual(keyboard.holder, .button("send"))
            try XCTUnwrap(send()).activate()
            try await window.wait("the answer on its way") { network.replies.isAsked }
            try await test(keyboard, network)
        }
    }

    @MainActor
    private func openRequest(_ number: Int, _ keyboard: Keyboard) async throws {
        keyboard.window.state.needsYou.follow(RequestTarget(project: "p".opaqueID, request: "request-\(number)".opaqueID))
        try await assertShows(number, keyboard)
        try await keyboard.window.wait("the field of request \(number)") { keyboard.field?.stringValue.isEmpty == true }
        try await Task.sleep(for: .milliseconds(500))
    }

    @MainActor
    private func assertShows(_ number: Int, _ keyboard: Keyboard) async throws {
        try await keyboard.window.wait("request \(number)") { try await keyboard.window.holds("\(Self.heading) === 'Question \(number)'") }
    }

    @MainActor
    func testAfterAnAnswerThePageGoesOnAndGetsTheKeyboard() async throws {
        try await sending { keyboard, network in
            XCTAssertNil(keyboard.field, "The strip has no field while the answer is on its way")
            network.replies.goOn()
            try await assertShows(2, keyboard)
            try await Task.sleep(for: .milliseconds(500))
            XCTAssertEqual(keyboard.holder, .page)
        }
    }

    @MainActor
    func testALateReplyLeavesTheKeyboardWithAnotherField() async throws {
        try await sending { keyboard, network in
            let field = NSTextField(frame: .init(x: 5, y: 5, width: 200, height: 24))
            keyboard.window.window.contentView?.addSubview(field)
            try keyboard.begin(field)
            try await keyboard.type("v")
            network.replies.goOn()
            try await assertShows(2, keyboard)
            try await Task.sleep(for: .milliseconds(500))
            XCTAssertEqual(keyboard.holder, .field)
            try await keyboard.type("v")
            XCTAssertEqual(field.stringValue, "vv")
        }
    }

    /// The owner went on alone. Then the reply moves nothing, and the text of the new answer goes on.
    @MainActor
    func testALateReplyMovesNobodyWhoIsInAnotherRequest() async throws {
        try await sending { keyboard, network in
            // Another one follows in the list, so a wrong step would be seen.
            try await openRequest(2, keyboard)
            try keyboard.begin(try XCTUnwrap(keyboard.field))
            try await keyboard.type("n")
            network.replies.goOn()
            try await Task.sleep(for: .milliseconds(1_200))
            try await assertShows(2, keyboard)
            XCTAssertEqual(keyboard.holder, .field)
            try await keyboard.type("v")
            XCTAssertEqual(keyboard.field?.stringValue, "nv")
        }
    }
}
