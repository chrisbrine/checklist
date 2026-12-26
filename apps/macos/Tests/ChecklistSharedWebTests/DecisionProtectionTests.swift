@testable import ChecklistTrustedControls
import AppKit
import ChecklistOwner
@testable import ChecklistTransport
import XCTest
@testable import ChecklistSharedWeb

final class DecisionProtectionTests: XCTestCase {
    func testSelectionIsTheOnlyProposal() throws {
        let valid = ["version": "1", "view": "here", "number": "7", "operation": "proposal",
                     "item": "A", "round": "R", "target": "T", "revision": "4"]
        XCTAssertNoThrow(try DesktopRequest(valid, view: "here", after: 6))
        for field in ["method", "arguments", "command_id", "note", "choice", "candidate", "suggestion", "basis", "trust", "frame"] {
            var body = valid
            body[field] = field == "note" ? String(repeating: "x", count: 4001) : "media_decide"
            XCTAssertThrowsError(try DesktopRequest(body, view: "here", after: 0), field)
        }
        var wrong: [String: Any] = valid
        wrong["item"] = 7
        XCTAssertThrowsError(try DesktopRequest(wrong, view: "here", after: 0))
        XCTAssertThrowsError(try DesktopRequest(valid, view: "there", after: 0))
        XCTAssertThrowsError(try DesktopRequest(valid, view: "here", after: 7))
    }

    func testViewPermitIsBoundToEveryInstallationField() throws {
        let scope = try InstallationScope(origin: ServerOrigin("https://fixture.invalid"), serverID: "alpha", incarnation: "one",
                                          authorityEpoch: "1", issuer: "test", issuerGeneration: "2")
        let permission = StripPermission(scope)
        let bytes = try JSONEncoder().encode(scope)
        let original = try XCTUnwrap(JSONSerialization.jsonObject(with: bytes) as? [String: Any])
        try permission.check(scope)
        for name in ["serverID", "incarnation", "authorityEpoch", "issuer", "issuerGeneration"] {
            var fields = original
            fields[name] = try XCTUnwrap(original[name] as? String) + "2"
            let changed = try JSONDecoder().decode(InstallationScope.self, from: JSONSerialization.data(withJSONObject: fields))
            XCTAssertThrowsError(try permission.check(changed), name)
        }
        let neighbor = try InstallationScope(origin: ServerOrigin("https://neighbor.invalid"), serverID: "alpha", incarnation: "one",
                                             authorityEpoch: "1", issuer: "test", issuerGeneration: "2")
        XCTAssertThrowsError(try permission.check(neighbor))
        permission.revoke()
        XCTAssertThrowsError(try permission.check(scope))
    }

    private let actions = ["accepted", "keep", "clear", "withdraw", "publish", "retry", "ack", "1", "2", "needs_look", "changes_requested"]

    private func started(_ name: String, source: StripInput.Source = .mouse) -> StripInput {
        var input = StripInput()
        input.presented(at: 0, held: false)
        XCTAssertTrue(input.begin(.init(source: source, control: name, onset: 4), trusted: true, focused: true, single: true))
        return input
    }

    func testTrustFocusTargetAndExpiry() {
        for control in actions {
            for source in [StripInput.Source.mouse, .key(49), .accessibility] {
                var input = StripInput()
                input.presented(at: 0, held: false)
                let press = StripInput.Press(source: source, control: control, onset: 4)
                XCTAssertFalse(input.begin(press, trusted: false, focused: true, single: true))
                if source != .mouse { XCTAssertFalse(input.begin(press, trusted: true, focused: false, single: true)) }
                XCTAssertTrue(input.begin(press, trusted: true, focused: true, single: true))
                XCTAssertFalse(input.consume(source, control: "other", now: 4))
                XCTAssertFalse(input.consume(source, control: control, now: 4))
                XCTAssertTrue(input.begin(press, trusted: true, focused: true, single: true))
                XCTAssertTrue(input.consume(source, control: control, now: 4))
                XCTAssertFalse(input.consume(source, control: control, now: 4))
            }
            for ms in [499, 500, 501] {
                var input = started(control)
                XCTAssertEqual(input.consume(.mouse, control: control, now: 4 + Double(ms) / 1000), ms <= 500)
            }
        }
    }

    func testSettleFromReleaseAndNoChangeBack() {
        for ms in [399, 400, 401] {
            var input = started("keep")
            input.reset(held: true)
            input.presented(at: 5, held: true)
            let early = StripInput.Press(source: .key(49), control: "keep", onset: 6)
            XCTAssertFalse(input.begin(early, trusted: true, focused: true, single: true))
            input.presented(at: 7, held: false)
            let press = StripInput.Press(source: .accessibility, control: "keep", onset: 7 + Double(ms) / 1000)
            XCTAssertEqual(input.begin(press, trusted: true, focused: true, single: true), ms >= 400)
        }
        for replacement in actions {
            var input = started("changes_requested")
            input.reset(held: false)
            input.presented(at: 4.01, held: false)
            XCTAssertFalse(input.consume(.mouse, control: "changes_requested", now: 4.02))
            let early = StripInput.Press(source: .mouse, control: replacement, onset: 4.05)
            XCTAssertFalse(input.begin(early, trusted: true, focused: false, single: true))
        }
    }

    func testDoubleClickAcrossReceiptAndView() {
        var history = ClickHistory()
        XCTAssertTrue(history.single(at: .zero, time: 1, count: 1, interval: 0.6))
        XCTAssertFalse(history.single(at: .init(x: 1, y: 2), time: 1.45, count: 1, interval: 0.6))
        XCTAssertFalse(history.single(at: .zero, time: 2.5, count: 2, interval: 0.6))
        XCTAssertTrue(history.single(at: .zero, time: 3.4, count: 1, interval: 0.6))
        var input = StripInput()
        input.presented(at: 0, held: false)
        let click = StripInput.Press(source: .mouse, control: "withdraw", onset: 0.45)
        XCTAssertFalse(input.begin(click, trusted: true, focused: true, single: false))
    }

    func testFastLoopsRequireOneSecondAndIndependentDraw() {
        for witnessed in [true, false] {
            var loop = VisibleLoop()
            for i in 0..<240 {
                let start = Double(i) / 240
                loop.present(i % 8, last: i % 8 == 7, seconds: 1 / 240 - 1e-12, at: start, witnessed: witnessed)
                if i == 7 { XCTAssertFalse(loop.seen(at: 0.033, visible: true)) }
                if i == 239 { XCTAssertFalse(loop.seen(at: 0.999, visible: true)) }
            }
            XCTAssertEqual(loop.seen(at: 1, visible: true), witnessed)
        }
    }

    func testSlowLoopFinalDwellAndBadTraces() {
        for markers in [[0, 1, 2], [0, 2], [2, 0, 1], [0, 1, 1, 2], [0]] {
            var loop = VisibleLoop()
            var time = 0.0
            for marker in markers {
                loop.present(marker, last: marker == 2, seconds: 0.5, at: time, witnessed: true)
                for step in 1...8 {
                    let instant = time + Double(step) / 16
                    let seen = loop.seen(at: instant, visible: true)
                    XCTAssertEqual(seen, markers == [0, 1, 2] && instant == 1.5)
                }
                time += 0.5
            }
        }
    }

    func testPosterStillInterruptionAndForegroundCover() {
        for interrupted in [true, false] {
            var loop = VisibleLoop()
            loop.present(0, last: true, seconds: 1, at: 0, witnessed: true)
            for ms in stride(from: 0, through: 990, by: 10) {
                XCTAssertFalse(loop.seen(at: Double(ms) / 1000, visible: !(interrupted && ms == 990)))
            }
            XCTAssertEqual(loop.seen(at: 1, visible: true), !interrupted)
        }
        var stalled = VisibleLoop()
        stalled.present(0, last: true, seconds: 1, at: 0, witnessed: true)
        XCTAssertFalse(stalled.seen(at: 1, visible: true))
    }

    @MainActor func testWindowServerBoundsAndUnknownCoverage() {
        let rect = CGRect(x: 20, y: 20, width: 300, height: 80)
        let own = [kCGWindowNumber as String: 7]
        let cover: [String: Any] = [kCGWindowNumber as String: 9, kCGWindowBounds as String: rect.dictionaryRepresentation]
        XCTAssertTrue(StripVisibility.uncovered(rect, window: 7, windows: [own, cover]))
        XCTAssertFalse(StripVisibility.uncovered(rect, window: 7, windows: [cover, own]))
        XCTAssertFalse(StripVisibility.uncovered(rect, window: 7, windows: [[:], own]))
        XCTAssertFalse(StripVisibility.uncovered(rect, window: 7, windows: []))
    }

    func testPlainTextAndOverflow() {
        let markup = "<button>Accept</button> <script>steal()</script>"
        XCTAssertEqual(StripText.plain(markup + "\u{202E}\u{2069}"), markup)
        XCTAssertTrue(StripText.overflow(String(repeating: "M", count: 4000), width: 350))
        XCTAssertTrue(StripText.overflow("a\nb\nc\nd\ne", width: 620))
        XCTAssertFalse(StripText.overflow("Easy to read", width: 500))
    }
}
