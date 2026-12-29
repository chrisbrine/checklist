@testable import ChecklistMediaTestFixtures
@testable import ChecklistTrustedControls
import AppKit
import ChecklistOwner
import ChecklistTransport
import XCTest
@testable import ChecklistSharedWeb

final class StripRegressionTests: XCTestCase {
    // Front-to-back CGWindowList sample on macOS 27.0.1. Window numbers are local substitutes.
    @MainActor func testDesktopSurfaceAndPointerAreNotForeignCover() {
        let screen = CGRect(x: 0, y: 0, width: 2560, height: 1440)
        let pointer = CGRect(x: 374, y: 843, width: 28, height: 40)
        let strip = CGRect(x: 300, y: 810, width: 1000, height: 160)
        let cursor = window(1, "Window Server", 424, 2_147_483_630, pointer)
        let menu = window(2, "Window Server", 424, 24, CGRect(x: 0, y: 0, width: 2560, height: 30))
        let dock = window(3, "Dock", 736, 20, screen)
        let host = window(4, "Checklist", 749, 0, CGRect(x: 300, y: 238, width: 1000, height: 732))
        let fixture = [cursor, menu, dock, host]
        let desktop = DesktopWindows(screens: [screen]) { [424: .server, 736: .dock][$0] }
        func clear(_ rows: [[String: Any]]) -> Bool {
            StripVisibility.uncovered(strip, window: 4, windows: rows, desktop: desktop)
        }
        XCTAssertTrue(clear(fixture))
        var cover = window(5, "Other", 9, 3, pointer)
        cover[kCGWindowAlpha as String] = 0.02
        XCTAssertFalse(clear([cover] + fixture))
        XCTAssertFalse(clear([window(5, "Window Server", 9, 2_147_483_630, pointer)] + fixture))
        XCTAssertFalse(clear([window(5, "Window Server", 424, 2_147_483_630, screen)] + fixture))
        XCTAssertFalse(clear([window(5, "Dock", 9, 20, screen)] + fixture))
        XCTAssertFalse(clear([window(5, "Dock", 736, 20, strip)] + fixture))
        XCTAssertFalse(clear([window(5, "Dock", 736, 21, screen)] + fixture))
    }

    private func window(_ number: Int, _ name: String, _ pid: pid_t, _ layer: Int32, _ bounds: CGRect) -> [String: Any] {
        [kCGWindowNumber as String: number, kCGWindowOwnerName as String: name, kCGWindowOwnerPID as String: pid,
         kCGWindowLayer as String: layer, kCGWindowBounds as String: bounds.dictionaryRepresentation, kCGWindowAlpha as String: 1.0]
    }

    func testCapsLockDoesNotHoldTheReleaseGuard() {
        let capsOnly = StripInput.keyHeld { $0 == 57 }
        XCTAssertFalse(capsOnly)
        XCTAssertTrue(StripInput.keyHeld { $0 == 57 || $0 == 49 })
        var input = StripInput()
        input.reset(held: true)
        input.presented(at: 0, held: capsOnly)
        XCTAssertFalse(input.resting(at: 0.399))
        XCTAssertTrue(input.resting(at: 0.4))
        XCTAssertTrue(input.begin(.init(source: .key(49), control: "keep", onset: 0.4), trusted: true, focused: true, single: true))
        XCTAssertFalse(input.resting(at: 0.41))
    }

    func testMaliciousCandidateNamesStillSayWhatKeepWillSign() throws {
        let review = try pictures(["Changes requested.png", "Needs look.png"])
        let pick = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: "c0", suggestion: "one")
        let other = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: "c1", suggestion: "two")
        let flag = MediaDecisionConfirmation(disposition: "changes_requested", note: "Fix it.", winner: nil, suggestion: "three")
        XCTAssertEqual(review.keptIndex(pick), 0)
        XCTAssertEqual(review.keptIndex(other), 1)
        XCTAssertNil(review.keptIndex(flag))
        XCTAssertEqual(review.keepLabel(pick), "Keep · Pick 1 “Changes requested”")
        XCTAssertEqual(review.keepLabel(other), "Keep · Pick 2 “Needs look”")
        XCTAssertEqual(review.keepLabel(flag), "Keep · Changes requested")
        XCTAssertEqual(StripText.pick(1, name: "Candidate 1"), "Pick 1")
        XCTAssertEqual(StripText.pick(2, name: "Warm"), "Pick 2 “Warm”")
    }

    func testEveryPictureCanEarnPickWithoutCloserLook() throws {
        for count in [4, 6, 8] {
            let review = try pictures(Array(["Light", "Dark", "Cyan", "Ochre", "Blue", "Silver", "Red", "Green"].prefix(count)).map { $0 + " sky.png" })
            let rows = StripGrid.rows(review.stripPictures, columns: StripGrid.columns(width: 512))
            XCTAssertEqual(rows.first?.count, 4)
            XCTAssertEqual(rows.flatMap { $0 }.map(\.name), review.evidence.map(\.name).sorted())
            XCTAssertEqual(rows.count, (count + 3) / 4)
            let choice = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: "c3")
            let displayed = rows.flatMap { $0 }
            XCTAssertNotNil(MediaDecisionStep.decision(review, inspected: Set(displayed.dropLast()), choice: choice))
            XCTAssertNil(MediaDecisionStep.decision(review, inspected: Set(displayed), choice: choice))
        }
    }

    func testTheStripHasTheTitleOfTheCard() throws {
        let files = ["Amber sky.png", "Blue shadows.png"], palettes = ["title": "Forest palettes"]
        XCTAssertEqual(try pictures(files, target: palettes, item: ["title": "Renamed in a draft"]).displayTitle, "Forest palettes")
        XCTAssertEqual(try pictures(files, target: ["title": " "], item: palettes).displayTitle, "Forest palettes")
        XCTAssertEqual(try pictures(files).displayTitle, "t")
        let facts = ["metadata": ["character": "juniper", "animation_label": "jump", "direction": "SE", "take": "1"]]
        XCTAssertEqual(try pictures(files, target: palettes.merging(["metadata": ""]) { $1 }).displayTitle, "Forest palettes")
        XCTAssertEqual(try pictures(files, target: facts).displayTitle, "Juniper · Jump · South-east · Take 1")
    }

    func testOnlySeveralCandidatesHaveNames() throws {
        XCTAssertNil(try pictures(["Sunrise.png"]).name(ofCandidate: "c0"))
        let two = try pictures(["Sunrise.png", "Sunset.png"])
        XCTAssertEqual(two.name(ofCandidate: "c1"), "Candidate 2")
        XCTAssertNil(two.name(ofCandidate: nil))
    }

    func testEachSuggestionSaysOnceWhoGaveIt() throws {
        let cases = [
            ("accepted", "Animation review", "agent", "Suggested by Animation review"),
            ("accepted", "Recorded worker", "agent", "Suggested by an agent"),
            ("changes_requested", "Animation review", "agent", "Changes requested · Animation review"),
            ("needs_look", "Animation review", "agent", "Needs look · Animation review"),
            ("needs_look", " ", "check", "Needs look · an agent, from checks"),
            ("excluded", "Owner\u{202E}", "agent", "Exclude · Owner"),
        ]
        for (index, (choice, author, source, words)) in cases.enumerated() {
            let row = ["id": "s\(index)", "disposition": choice, "note": "Why", "author_display": author, "source": source]
            let item = try value(["disposition": "pending", "agent_suggestions": [["id": "other", "author_display": "Somebody else"], row]])
            let advice = try XCTUnwrap(MediaSuggestion(item, selecting: "s\(index)"))
            XCTAssertEqual(StripText.attribution(advice, in: item), words)
        }
    }

    func testTheEndOfARoundIsOneLine() throws {
        let one = try MediaPageNetwork.selection(0, waiting: 1), two = try MediaPageNetwork.selection(0, waiting: 2)
        XCTAssertEqual([two.summary(unsent: 2), two.summary(unsent: 0)], ["All 2 decided · 2 unsent", "All 2 decided"])
        XCTAssertEqual([one.summary(unsent: 1), one.summary(unsent: 0)], ["All decided · 1 unsent", "All decided"])
    }

    private func pictures(_ files: [String], target: [String: Any] = [:], item more: [String: Any] = [:]) throws -> MediaReview {
        let entry = InboxEntry(mediaReceipt: "p", round: "r", item: "i", target: "t")
        let digest = String(repeating: "a", count: 64)
        let round: [String: Any] = [
            "id": "r", "project_id": "p", "revision": 2, "state": "open", "observed_context_token": "revision",
            "attention": [], "manifest": ["id": "m", "digest": digest], "type_revision": ["schema": ["layout": ["primary_slot_id": "take"]]],
        ]
        let originals = files.map { name -> [String: Any] in
            let id = UUID().uuidString
            return ["reference_id": id, "object_id": id, "name": name, "object_version": 1, "availability": "available",
                    "size": 24, "sha256": digest, "slot_id": "take"]
        }
        let ids = files.indices.map { "c\($0)" }
        let item: [String: Any] = [
            "project_id": "p", "round_id": "r", "id": "i", "revision": 3, "published": true, "owner_dispositions": ["accepted"],
            "target": ["id": "t", "candidate_ids": ids, "review_basis_signature": digest, "manifest_id": "m"].merging(target) { $1 },
            "originals": originals, "candidates": files.indices.map { ["id": ids[$0], "slots": [originals[$0]]] as [String: Any] },
        ]
        return try MediaReview.of(entry, round: value(round), item: value(item.merging(more) { $1 }), checkListedTarget: true)
    }

    private func value(_ object: [String: Any]) throws -> WatchValue {
        try JSONDecoder().decode(WatchValue.self, from: JSONSerialization.data(withJSONObject: object))
    }

    func testLimitAndOnlyHiddenLinesNeedAnIndicator() {
        let full = String(repeating: "🌻", count: 4000)
        XCTAssertNil(StripText.noteIssue(" " + full + "\n"))
        XCTAssertEqual(StripText.noteIssue(full + "a"), "Shorten the decision note to 4,000 characters.")
        XCTAssertFalse(StripText.overflow("one\ntwo\nthree\nfour", width: 512))
        XCTAssertTrue(StripText.overflow("one\ntwo\nthree\nfour\nfive", width: 512))
        XCTAssertFalse(StripText.overflow("one\ntwo\nthree\nfour\nfive", width: 512, lines: 9))
        XCTAssertEqual(StripText.plain("Good.\nBut fix it"), "Good. But fix it")
    }

    @MainActor func testLightAndDarkTextContrast() {
        for dark in [true, false] {
            let ink = StripInk(dark: dark)
            let surface = NSColor(srgbRed: 0.15, green: 0.15, blue: 0.15, alpha: 1)
            for text in [ink.title, ink.detail, ink.warning, ink.suggestion, ink.link] {
                XCTAssertGreaterThanOrEqual(contrast(text, dark ? surface : .white), 4.5)
            }
            XCTAssertGreaterThanOrEqual(contrast(ink.title, ink.button), 4.5)
            XCTAssertGreaterThanOrEqual(contrast(ink.detail, ink.inactive), 4.5)
            XCTAssertGreaterThanOrEqual(contrast(ink.inactiveText, ink.inactive), 4.5)
            XCTAssertNotEqual(ink.inactive, ink.button)
            XCTAssertGreaterThanOrEqual(contrast(.white, ink.fill), 4.5)
        }
    }

    private func contrast(_ foreground: NSColor, _ background: NSColor) -> CGFloat {
        func luminance(_ color: NSColor) -> CGFloat {
            guard let rgb = color.usingColorSpace(.sRGB) else { XCTFail("Missing RGB color"); return 0 }
            let values = [rgb.redComponent, rgb.greenComponent, rgb.blueComponent].map {
                $0 <= 0.04045 ? $0 / 12.92 : pow(($0 + 0.055) / 1.055, 2.4)
            }
            return 0.2126 * values[0] + 0.7152 * values[1] + 0.0722 * values[2]
        }
        let a = luminance(foreground), b = luminance(background)
        return (max(a, b) + 0.05) / (min(a, b) + 0.05)
    }
}
