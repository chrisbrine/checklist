import XCTest
@testable import ChecklistOwner
@testable import ChecklistStyle
@testable import ChecklistTransport

/// CL-824: the rules of the take card, from the retired page (CL-421, CL-428).
@MainActor
final class MediaCardRuleTests: XCTestCase {
    func testTheLabelNamesTheFieldValuesInPlainWords() throws {
        XCTAssertEqual(MediaTakeLabel.text(try wire(["character": "vesper_tyrants mantle", "animation_label": "sit", "direction": "SW", "take": "2"])),
                       "Vesper tyrants mantle · Sit · South-west · Take 2")
        XCTAssertEqual(MediaTakeLabel.text(try wire(["character": "Grub", "take": "take 1"])), "Grub · Action not set · Direction not set · Take 1")
        XCTAssertNil(MediaTakeLabel.text(try wire([:])))
        let named = try wire(["layout": ["frame_rate_field_id": "speed"]]), fixed = try wire(["layout": ["frame_rate": 24]])
        XCTAssertEqual(MediaTakeLabel.rate(try wire(["frame_rate": 8]), .null), 8)
        XCTAssertNil(MediaTakeLabel.rate(try wire(["frame_rate": 0]), .null))
        XCTAssertEqual(MediaTakeLabel.rate(try wire(["speed": 240, "frame_rate": 8]), named), 240)
        XCTAssertEqual(MediaTakeLabel.rate(try wire([:]), fixed), 24)
    }

    func testTheNewestCurrentSuggestionIsAdviceWithItsAuthor() throws {
        func item(_ disposition: String, _ suggestion: [String: Any]) throws -> WatchValue {
            try wire(["disposition": disposition, "agent_suggestions": [["id": "x", "disposition": "excluded"], suggestion.merging(["id": "s"]) { $1 }]])
        }
        let named = try XCTUnwrap(MediaSuggestion(item("pending", ["disposition": "accepted", "note": " Good. ", "author_display": "Robin"])))
        XCTAssertEqual(named.reason, "Accept suggested by Robin. Keep it or change it.")
        XCTAssertTrue(named.keeps("accepted", note: "Good.\n", winner: nil))
        XCTAssertFalse(named.keeps("accepted", note: "Good, but slow.", winner: nil))
        XCTAssertFalse(named.keeps("needs_look", note: "Good.", winner: nil))
        let flag = try XCTUnwrap(MediaSuggestion(item("stale", ["disposition": "needs_look", "author_display": "Recorded worker", "source": "check"])))
        XCTAssertEqual(flag.reason, "Flagged from checks by the agent that prepared this round. Keep it or change it.")
        XCTAssertNil(MediaSuggestion(try item("accepted", ["disposition": "accepted"])), "The owner decided already")
    }

    /// Each row: what fills the box, what the owner does, the next suggestion, then the shown and the saved text.
    func testASuggestionsTextLeavesWithItAndTheOwnersStays() {
        let rows: [(typed: String?, next: (String, String)?, shown: String, saved: String)] = [
            (nil, ("a", "A"), "A", ""), (nil, ("b", "B"), "B", ""), (nil, ("b", ""), "", ""), (nil, nil, "", ""),
            ("mine", ("a", "A"), "mine", "mine"), ("mine", ("b", "B"), "mine", "mine"), ("mine", nil, "mine", "mine"),
            ("", ("a", "A"), "", ""), ("", ("b", "B"), "B", ""), (" \n", ("b", "B"), "B", ""), ("", nil, "", ""), ("A", ("b", "B"), "B", ""),
        ]
        for row in rows {
            var box = MediaAdvised()
            box.follow("a", "A")
            if let typed = row.typed { box.write(typed, isAdvised: true) }
            box.follow(row.next?.0, row.next?.1)
            XCTAssertEqual([box.value, box.own], [row.shown, row.saved], "\(row)")
        }
        var restored = MediaAdvised()
        restored.follow("a", "A")
        restored.restore("mine")
        restored.follow("b", "mine")
        restored.follow("c", "C")
        XCTAssertEqual(restored.value, "mine", "The owner's own text stays, also when an agent writes the same")
        var form = MediaAdvised()
        form.follow("a", "A")
        form.write("A", isAdvised: false)
        XCTAssertEqual(form.own, "A", "A view that does not show the advice keeps the same words as the owner's")
        form.follow("b", "B")
        XCTAssertEqual(form.value, "A")
    }

    func testTheFirstVideoReferenceStandsBesideTheTakeElseTheFirstPicture() throws {
        let order = [("model_sheet", "Model sheet"), ("concept_art", "Concept art"), ("reference", "Earlier take")]
        let schema = try wire(["layout": ["reference_slot_ids": order.map(\.0)], "slots": order.map { ["id": $0.0, "label": $0.1] }])
        let scope = MediaOriginal.Target(project: "p".opaqueID, round: "r".opaqueID, item: "i".opaqueID, target: "t".opaqueID)
        func labels(_ files: [(slot: String, name: String)]) throws -> [[String]] {
            let item = try wire(["originals": files.map { ["reference_id": $0.slot] },
                                 "candidates": [["slots": files.map { ["slot_id": $0.slot, "reference_id": $0.slot] }]]])
            let originals = files.map { MediaOriginal.managed($0.slot.opaqueID, scope, $0.name, 1, fixtureDigest, 1) }
            let pieces = MediaPieces(originals, item: item, schema: schema)
            return [pieces.main.map(\.label), pieces.others.map(\.label), pieces.rest.map(\.name)]
        }
        let take = ("take", "take.mp4"), pictures = [("concept_art", "art.png"), ("model_sheet", "sheet.png")]
        XCTAssertEqual(try labels([take]), [["Take"], [], []])
        XCTAssertEqual(try labels([take] + pictures), [["New take", "Model sheet"], ["Concept art"], []])
        XCTAssertEqual(try labels([take] + pictures + [("reference", "earlier.mp4")]), [["New take", "Earlier take"], ["Model sheet", "Concept art"], []])
        XCTAssertEqual(try labels([take, ("reference", "voice.wav")]), [["Take"], [], ["voice.wav"]])
    }

    func testThePicturesShrinkBeforeTheDecisionLeavesTheScreen() {
        func plan(_ width: CGFloat, _ height: CGFloat, _ pictures: Int, panel: CGFloat = 130, scale: CGFloat = 1) -> TakePlan {
            TakePlan(room: CGSize(width: width, height: height), pictures: pictures, panelHeight: panel, scale: scale)
        }
        let two = plan(828, 596, 2), one = plan(828, 596, 1), wide = plan(1_200, 700, 2)
        XCTAssertFalse(two.beside)
        XCTAssertTrue((380...400).contains(two.side), "\(two.side)")
        XCTAssertTrue(one.beside && wide.beside)
        XCTAssertEqual(one.side, 512)
        XCTAssertGreaterThanOrEqual(wide.side, 400)
        let rooms = stride(from: 200, through: 1_600, by: 100).flatMap { width in stride(from: 80, through: 900, by: 60).map { (width, $0) } }
        for (width, height) in rooms {
            for scale in [0.8, 1, 1.8] {
                let plan = plan(CGFloat(width), CGFloat(height), 2, panel: 300, scale: scale)
                for shape in [CGSize(width: 512, height: 512), CGSize(width: 1_600, height: 562), CGSize(width: 1_024, height: 1_536)] {
                    let fitted = TakePlan.fit(shape, in: plan.limit)
                    XCTAssertLessThanOrEqual(fitted.height, CGFloat(height), "\(width) x \(height), text \(scale)")
                    XCTAssertLessThanOrEqual(fitted.width, plan.side)
                }
            }
        }
    }
}
