import ChecklistTestFixtures
@testable import ChecklistMediaTestFixtures
@testable import ChecklistTrustedControls
import AppKit
import WebKit
import XCTest
@testable import ChecklistOwner
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

/// Exercise the real SwiftUI binding. AppKit can write its value back on focus alone.
@MainActor final class StripFieldTests: XCTestCase {
    let praise = "The warm one is better."

    func withStrip(_ note: String, waiting: Int = 1,
                   _ test: (HostedView, StripCard, OwnerFixture, MediaPageNetwork) async throws -> Void) async throws {
        let take = MediaPageNetwork.Take(suggestion: ("accepted", note), files: [("take", "Warm.png"), ("take", "Cool.png")], isPair: true)
        let network = try await MediaPageNetwork(Array(repeating: take, count: waiting), sheet: (64, 64))
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(12)
            let session = StripSession()
            let view = HostedView(DecisionStrip(session: session))
            defer { view.close(); session.clear() }
            session.display(try MediaPageNetwork.selection(0, waiting: waiting), client: fixture.client)
            try await view.wait("the first take") { session.card?.review != nil && session.card?.state.isReading == false }
            let card = try XCTUnwrap(session.card)
            // As in SharedDeskTests, start the offscreen interaction with inspected synthetic originals.
            card.seen = Set(try XCTUnwrap(card.review).evidence)
            try await view.wait("Keep") { self.button("keep", view)?.isEnabled == true }
            try await test(view, card, fixture, network)
        }
    }

    func button(_ key: String, _ view: HostedView) -> DecisionButton? {
        view.views(DecisionButton.self).first { $0.key == key }
    }

    private func click(_ field: NSTextField, in window: NSWindow) throws {
        let point = field.convert(CGPoint(x: 24, y: field.bounds.midY), to: nil)
        func mouse(_ type: NSEvent.EventType) throws -> NSEvent {
            try XCTUnwrap(NSEvent.mouseEvent(with: type, location: point, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                                            windowNumber: window.windowNumber, context: nil, eventNumber: 1, clickCount: 1, pressure: 1))
        }
        // The field editor tracks until mouse-up synchronously.
        NSApp.postEvent(try mouse(.leftMouseUp), atStart: true)
        field.mouseDown(with: try mouse(.leftMouseDown))
    }

    private func key(_ text: String, code: UInt16, in window: NSWindow) throws {
        for type in [NSEvent.EventType.keyDown, .keyUp] {
            let event = try XCTUnwrap(NSEvent.keyEvent(with: type, location: .zero, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: window.windowNumber, context: nil, characters: text, charactersIgnoringModifiers: text, isARepeat: false, keyCode: code))
            window.sendEvent(event)
        }
    }

    private enum Focus { case click, tab, shortcut, more }

    func testDesktopKeepAndFlagOnlyFocusTheCurrentTakeEvenWithSingleKeysOff() async throws {
        try await withStrip(praise) { view, card, fixture, network in
            let menu = MediaTakeCommands(card: card)
            let session = try XCTUnwrap(card.session)
            session.shortcuts = false
            let window = try XCTUnwrap(card.gate.surface?.window)
            for (choice, key) in [(MediaTakeCommands.Choice.keep, "keep"), (.flag, "needs_look")] {
                card.gate.neutral()
                XCTAssertTrue(menu.available(choice))
                menu.focus(choice)
                XCTAssertTrue(window.firstResponder === (try XCTUnwrap(button(key, view))))
                XCTAssertTrue(session.card === card)
                XCTAssertNil(card.state.decision.result)
            }
            session.clear()
            XCTAssertFalse(menu.available(.keep))
            menu.focus(.flag)
            XCTAssertFalse(card.inspecting)
            XCTAssertTrue(network.decisions.values.isEmpty)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    @discardableResult private func read(_ way: Focus, _ view: HostedView, _ card: StripCard) async throws -> NSTextView {
        let field = try XCTUnwrap(view.views(NSTextField.self).first(where: \.isEditable))
        let window = try XCTUnwrap(field.window)
        card.gate.neutral()
        XCTAssertTrue(window.firstResponder === button("title", view))
        switch way {
        case .click: try click(field, in: window)
        case .tab: try key("\t", code: 48, in: window)
        case .shortcut: try key("n", code: 45, in: window)
        case .more: try await view.press("More note text")
        }
        try await view.wait("the note editor after \(way)") { field.currentEditor() != nil && card.editing }
        let editor = try XCTUnwrap(field.currentEditor() as? NSTextView)
        XCTAssertTrue(window.firstResponder === editor)
        XCTAssertEqual(editor.string, card.shown?.note)
        XCTAssertFalse(card.state.note.isOwn, "\(way)")
        XCTAssertEqual(card.keep?.suggestion, "suggestion-0", "\(way)")
        XCTAssertNotNil(button("keep", view))
        return editor
    }

    func testFocusAndPickTwoSignsTheNativeChoiceWithoutPraiseForOne() async throws {
        for way in [Focus.click, .tab, .shortcut] {
            try await withStrip(praise) { view, card, fixture, _ in
                try await read(way, view, card)
                try await verifyChoice("2", view, card, fixture)
            }
        }
    }

    func testMoreNoteTextStillAdoptsTheOriginalSuggestion() async throws {
        let long = Array(repeating: praise, count: 6).joined(separator: "\n")
        try await withStrip(long) { view, card, fixture, _ in
            try await read(.more, view, card)
            try await verifyChoice("keep", view, card, fixture)
        }
    }

    func testWrappedSuggestionAtSmallWindowShowsMoreNoteTextAndAdoptsUnchanged() async throws {
        let cases: [(String, Bool)] = [
            ("Keep the pause before the leap. The landing reads clearly.", false),
            ("Keep the pause\nbefore the leap. The landing reads clearly.", false),
            ("Keep the pause\nbefore the leap.\nThe landing reads clearly.", true),
        ]
        for (wrapped, stillOverflows) in cases {
            try await assertSmallWindowNote(wrapped, stillOverflows: stillOverflows)
        }
    }

    private func assertSmallWindowNote(_ wrapped: String, stillOverflows: Bool) async throws {
        let take = MediaPageNetwork.Take(suggestion: ("accepted", wrapped))
        let network = try await MediaPageNetwork([take], sheet: (64, 64))
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(12)
            let session = StripSession()
            let view = HostedView(DecisionStrip(session: session), size: CGSize(width: 600, height: 440))
            defer { view.close(); session.clear() }
            session.display(try MediaPageNetwork.selection(0), client: fixture.client)
            try await view.wait("the wrapped small-window take") { session.card?.review != nil && session.card?.state.isReading == false }
            let card = try XCTUnwrap(session.card)
            card.seen = Set(try XCTUnwrap(card.review).evidence)
            try await view.wait("Keep and More note text") {
                self.button("keep", view)?.isEnabled == true && view.isEnabled("More note text") &&
                    (card.gate.surface?.bounds.height ?? 999) <= 106
            }
            let surface = try XCTUnwrap(card.gate.surface)
            XCTAssertLessThanOrEqual(surface.bounds.height, 106, "Compact strip must leave >= 293 pt for the card")
            let editor = try await read(.more, view, card)
            XCTAssertEqual(editor.string, wrapped)
            let back = "Back to \(StripText.verb(card.waiting))"
            try await view.wait("compact expanded strip with Back") {
                view.isEnabled(back) && surface.bounds.height <= 112 && view.isEnabled("More note text") == stillOverflows
            }
            XCTAssertLessThanOrEqual(surface.bounds.height, 112, "Expanded compact strip must stay <= 112 pt")
            if stillOverflows {
                editor.scrollRangeToVisible(NSRange(location: editor.string.utf16.count, length: 0))
                let container = try XCTUnwrap(editor.textContainer)
                editor.layoutManager?.ensureLayout(for: container)
                let used = try XCTUnwrap(editor.layoutManager).usedRect(for: container)
                XCTAssertGreaterThan(used.height, editor.visibleRect.height, "3-line note scrolls inside the bounded 2-line editor")
                XCTAssertLessThanOrEqual(surface.bounds.height, 112, "Scrolling must not grow the compact strip")
            }
            let window = try XCTUnwrap(surface.window)
            try await view.press(back)
            try await view.wait("returning from note editor") {
                !card.editing && surface.bounds.height <= 106 &&
                    self.button(card.waiting, view).map { window.firstResponder === $0 } == true
            }
            XCTAssertLessThanOrEqual(surface.bounds.height, 106)
            XCTAssertTrue(window.firstResponder === button(card.waiting, view))
            try await verifyChoice("keep", view, card, fixture)
        }
    }

    private func verifyChoice(_ key: String, _ view: HostedView, _ card: StripCard, _ fixture: OwnerFixture) async throws {
        card.gate.neutral()
        try await view.wait("leaving the editor") { !card.editing }
        let notes = try await MediaPageNetwork.notes(fixture)
        XCTAssertNil(notes["item-0".opaqueID])
        XCTAssertNotNil(card.keep)
        let review = try XCTUnwrap(card.review)
        let native = MediaCardState(review.entry)
        native.show(review)
        if key == "2" { XCTAssertTrue(native.choose("candidate-0-b")) }
        let expected = native.choice("accepted")
        XCTAssertEqual(expected.suggestion, key == "2" ? nil : "suggestion-0")
        if key == "2" { XCTAssertEqual(expected.note, "") }
        let intent = try expected.action(review: review, inspected: review.inspection, client: fixture.client).intent
        let control = try XCTUnwrap(button(key, view))
        XCTAssertTrue(control.isEnabled)
        control.activate()
        try await view.wait("a recorded decision") { !card.state.isBusy && card.state.decision.result != nil }
        try compareSigned(intent, fixture)
    }

    private func compareSigned(_ native: OwnerIntent, _ fixture: OwnerFixture) throws {
        let parts = try native.parts()
        let requests = fixture.requests("/v1/commands/" + native.method)
        XCTAssertEqual(requests.count, 1)
        let request = try XCTUnwrap(requests.first)
        XCTAssertEqual(request.body, parts.wire)
        let args = try JSONSerialization.jsonObject(with: parts.normalized)
        let signed: [String: Any] = ["method": native.method, "project_id": "p", "args": args]
        let bytes = try JSONSerialization.data(withJSONObject: signed, options: [.sortedKeys, .withoutEscapingSlashes])
        let challenge = fixture.requests("/v1/auth/owner/challenges").first {
            $0.fields["command_id"] as? String == request.headers["checklist-command-id"]
        }
        XCTAssertEqual(challenge?.fields["payload_sha256"] as? String, bytes.ownerDigest)
    }

    func testTypingInTheFieldMakesAnOwnerDraftEvenAfterRestoringTheWords() async throws {
        try await withStrip(praise) { view, card, fixture, _ in
            let editor = try await read(.click, view, card)
            editor.insertText("Edited", replacementRange: NSRange(location: 0, length: editor.string.utf16.count))
            try await view.wait("an owner edit") { card.note == "Edited" }
            XCTAssertTrue(card.state.note.isOwn)
            XCTAssertNil(card.keep)
            editor.insertText(praise, replacementRange: NSRange(location: 0, length: editor.string.utf16.count))
            try await view.wait("the restored words") { card.note == self.praise }
            XCTAssertNil(card.keep)
            XCTAssertEqual(card.own("accepted", winner: "candidate-0-b").note, praise)
            let drafts = try await MediaPageNetwork.notes(fixture)
            XCTAssertEqual(drafts["item-0".opaqueID]?["note"].string, praise)
        }
    }
}

extension StripFieldTests {
    func testAnInputInThePageBetweenBothHalvesOfAPressEndsIt() async throws {
        try await withStrip(praise) { _, card, _, _ in
            XCTAssertTrue(card.gate.current())
            card.session?.stirred()
            XCTAssertFalse(card.gate.current(), "The guard asks again when the button goes up")
        }
    }

    func testInstantPageReadKeepsWithdrawBoundToThePreviousTake() async throws {
        try await withStrip(praise, waiting: 2) { view, card, fixture, network in
            let session = try XCTUnwrap(card.session)
            let next = try MediaPageNetwork.selection(1)
            network.onRecorded.add { [weak session, weak card, weak fixture] in
                guard let session, let fixture, session.card === card else { return }
                XCTAssertTrue(card?.state.isSending == true)
                session.display(next, client: fixture.client)
            }
            try XCTUnwrap(button("keep", view)).activate()
            try await view.wait("Withdraw for take 1 on take 2") {
                session.card?.review?.targetID == "target-1" && self.button("previous", view)?.isEnabled == true
            }
            let receipt = try XCTUnwrap(session.previous)
            XCTAssertEqual(receipt.review.targetID, "target-0")
            XCTAssertEqual(receipt.id, card.state.decision.result?.id.opaqueID)
            let withdraw = try XCTUnwrap(button("previous", view))
            withdraw.activate()
            withdraw.activate()
            try await view.wait("withdrawal") { session.previous == nil && !card.state.isBusy }
            XCTAssertEqual(network.decisions.values.map(\.method), ["media_adopt_suggestion", "media_decision_withdraw"])
            XCTAssertEqual(network.decisions.values.last?.fields["item"], "item-0")
            XCTAssertEqual(session.selected?.item, "item-1")
        }
    }

    func testAllDecidedOffersNextRoundOnlyAfterSending() async throws {
        try await withStrip(praise) { view, card, fixture, network in
            let session = try XCTUnwrap(card.session)
            try XCTUnwrap(button("keep", view)).activate()
            try await view.wait("acceptance") { !card.state.isBusy && card.state.decision.result != nil }
            session.display(try MediaPageNetwork.selection(0, revision: 4, waiting: 0), client: fixture.client)
            try await view.wait("Send result") { self.button("send", view)?.isEnabled == true }
            XCTAssertNil(button("next", view))
            XCTAssertTrue(view.shows("All decided · 1 unsent"))
            XCTAssertFalse(view.texts.contains { $0.contains("cannot send") || $0.contains("Watching") })
            session.display(try MediaPageNetwork.selection(0, revision: 4, waiting: 0, sent: true), client: fixture.client)
            try await view.wait("Next round") { self.button("next", view)?.isEnabled == true }
            XCTAssertNil(button("send", view))
            XCTAssertTrue(view.shows("All decided"))
            let next = try XCTUnwrap(button("next", view))
            XCTAssertEqual(next.title, "Next round · Foxglove meadow")
            XCTAssertTrue(next.primary)
            let config = WKWebViewConfiguration()
            config.websiteDataStore = .nonPersistent()
            let page = WKWebView(frame: .zero, configuration: config)
            defer { page.stopLoading() }
            session.page = page
            page.loadHTMLString("<title>Synthetic round</title>", baseURL: nil)
            try await view.wait("local page") { page.title == "Synthetic round" }
            next.activate()
            let hash = try await page.evaluateJavaScript("location.hash") as? String
            XCTAssertEqual(hash, "#project=p&tab=media&round=next")
            XCTAssertEqual(network.decisions.values.count, 1)
        }
    }
}
