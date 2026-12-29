@testable import ChecklistMediaTestFixtures
import AppKit
import ChecklistPageBrowser
import WebKit
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTrustedControls

/// CL-1023: a decision while the owner still has the cursor in the note. The page of the app stands in the same window.
extension StripFieldTests {
    private func write(_ text: String, _ view: HostedView) async throws -> NSTextView {
        let field = try XCTUnwrap(view.views(NSTextField.self).first(where: \.isEditable))
        XCTAssertTrue(field.window?.makeFirstResponder(field) == true)
        let editor = try XCTUnwrap(field.currentEditor() as? NSTextView)
        editor.insertText(text, replacementRange: NSRange(location: 0, length: editor.string.utf16.count))
        return editor
    }

    private func beside(_ view: HostedView) throws -> MediaBrowser {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        let page = MediaBrowser(frame: .init(x: 0, y: 0, width: 10, height: 10), configuration: configuration)
        try XCTUnwrap(view.views(DecisionButton.self).first?.window?.contentView).addSubview(page)
        return page
    }

    func testADecisionWithAnOpenNoteTakesItAlongAndEndsOnTheTitle() async throws {
        try await withStrip(praise, waiting: 2) { view, card, fixture, network in
            let session = try XCTUnwrap(card.session), page = try beside(view)
            defer { page.removeFromSuperview() }
            let editor = try await write("Move the left hand.", view), window = try XCTUnwrap(editor.window)
            try await view.wait("the note of the owner") { card.note == "Move the left hand." && self.button("changes_requested", view)?.isEnabled == true }
            XCTAssertTrue(window.firstResponder === editor)
            XCTAssertTrue(page.isGuest, "The page cannot take the keyboard from the note")
            try XCTUnwrap(button("changes_requested", view)).activate()
            try await view.wait("the decision") { !card.state.isBusy && card.state.decision.result != nil }
            XCTAssertEqual(network.decisions.values.map { $0.fields["note"] }, ["Move the left hand."])
            XCTAssertEqual(network.decisions.values.first?.fields["item"], "item-0")
            try await view.wait("the title") { window.firstResponder === self.button("title", view) }
            XCTAssertFalse(page.isGuest, "The keys of the page work again")
            session.display(try MediaPageNetwork.selection(1), client: fixture.client)
            try await view.wait("the next take") { session.card?.review?.targetID == "target-1" && session.card?.state.isReading == false }
            XCTAssertEqual(session.card?.note, praise, "The next take has its own suggestion and no word of the note before")
            XCTAssertEqual(session.card?.state.note.isOwn, false)
            XCTAssertFalse(window.firstResponder is NSText)
        }
    }

    /// The owner scrolled on while the decision was on its way, and begins the next note.
    func testALateDecisionLeavesTheKeyboardWithTheNextNote() async throws {
        try await withStrip(praise, waiting: 2) { view, card, fixture, network in
            let session = try XCTUnwrap(card.session)
            network.sending.add(1.5)
            _ = try await write("Move the left hand.", view)
            try await view.wait("the note of the owner") { self.button("changes_requested", view)?.isEnabled == true && card.state.note.isOwn }
            try XCTUnwrap(button("changes_requested", view)).activate()
            try await view.wait("the decision on its way") { fixture.requests("/v1/commands/media_decide").count == 1 }
            session.display(try MediaPageNetwork.selection(1), client: fixture.client)
            try await view.wait("the next take") { session.card?.review?.targetID == "target-1" && session.card?.state.isReading == false }
            let editor = try await write("Too fast", view)
            XCTAssertTrue(network.decisions.values.isEmpty, "The decision is still on its way")
            try await view.wait("the decision") { !card.state.isBusy && card.state.decision.result != nil }
            try await Task.sleep(for: .milliseconds(300))
            XCTAssertTrue(editor.window?.firstResponder === editor)
            XCTAssertEqual(session.card?.note, "Too fast")
            XCTAssertEqual(network.decisions.values.map { $0.fields["note"] }, ["Move the left hand."])
        }
    }
}
