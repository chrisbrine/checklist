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

    /// The web page runs the same cases (CL-825, apps/web/takes.test.js).
    func testEveryTakeHasItsPlaceAndOneReferenceStandsBesideIt() throws {
        let file = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("../Shared/take-pieces.json")
        let shared = try JSONDecoder().decode(WatchValue.self, from: Data(contentsOf: file)), slots = shared["slots"].array
        let scope = MediaOriginal.Target(project: "p".opaqueID, round: "r".opaqueID, item: "i".opaqueID, target: "t".opaqueID)
        XCTAssertGreaterThanOrEqual(shared["cases"].array.count, 24)
        for row in shared["cases"].array {
            let own = row.fields["own"] ?? shared["own"]
            let schema = try wire(["layout": ["primary_slot_id": own.string as Any? ?? NSNull(), "reference_slot_ids": slots.compactMap { $0["id"].string }],
                                   "slots": slots.map { ["id": $0["id"].string ?? "", "label": $0["label"].string ?? ""] }])
            let files = row["files"].array.map { (id: $0["name"].string ?? "", candidate: $0["candidate"].integer ?? 1, slot: $0["slot"].string ?? "") }
            let names = files.map(\.id).reduce(into: [String]()) { if !$0.contains($1) { $0.append($1) } }
            let candidates = Set(files.map(\.candidate)).sorted()
            let item = try wire(["originals": names.map { ["reference_id": $0] }, "target": ["candidate_ids": candidates.map { "candidate-\($0)" }],
                                 "candidates": candidates.map { place in
                                     ["id": "candidate-\(place)", "slots": files.filter { $0.candidate == place }.map { ["slot_id": $0.slot, "reference_id": $0.id] }] as [String: Any]
                                 }])
            let pieces = MediaPieces(names.map { MediaOriginal.managed($0.opaqueID, scope, $0, 1, fixtureDigest, 1) }, item: item, schema: schema)
            func told(_ piece: MediaPieces.Piece) -> [String] {
                [piece.label, piece.file?.name ?? "", piece.gap == nil ? "" : piece.file == nil ? "no file" : "no picture"]
            }
            func wanted(_ list: String) -> [[String]] { row[list].array.map { row in (0..<3).map { row.array.count > $0 ? row.array[$0].string ?? "" : "" } } }
            let name = row["name"].string ?? ""
            XCTAssertEqual(pieces.main.map(told), wanted("main"), name)
            XCTAssertEqual(pieces.others.map(told), wanted("others"), name)
            // What has no picture stays in the list where the owner opens it, also when it has a place.
            let places = pieces.main.filter { $0.gap != nil }.compactMap { $0.file?.name }
            XCTAssertEqual(pieces.rest.map(\.name).filter { !places.contains($0) }, row["rest"].array.compactMap(\.string), name)
            XCTAssertTrue(Set(places).isSubset(of: pieces.rest.map(\.name)), name)
        }
    }

    func testAPlaceWithoutAPictureNamesTheReasonAndTheWay() throws {
        let schema = try wire(["layout": ["reference_slot_ids": ["reference"]], "slots": [["id": "reference", "label": "Earlier take"]]])
        let scope = MediaOriginal.Target(project: "p".opaqueID, round: "r".opaqueID, item: "i".opaqueID, target: "t".opaqueID)
        func place(_ take: MediaOriginal?) throws -> String? {
            let earlier = MediaOriginal.managed("earlier".opaqueID, scope, "earlier.mp4", 1, fixtureDigest, 1)
            let rows = [["slot_id": "reference", "reference_id": "earlier"]] + (take == nil ? [] : [["slot_id": "take", "reference_id": "take"]])
            let item = try wire(["originals": rows, "candidates": [["slots": rows]]])
            let pieces = MediaPieces([earlier] + (take.map { [$0] } ?? []), item: item, schema: schema)
            XCTAssertEqual(pieces.main.map(\.label), ["New take", "Earlier take"])
            return pieces.main.first?.gap?.text
        }
        func take(_ name: String) -> MediaOriginal { .managed("take".opaqueID, scope, name, 1, fixtureDigest, 1) }
        XCTAssertNil(try place(take("take.mov")))
        XCTAssertEqual(try place(take("take")), "This page cannot draw “take”. Open it with Inspect original.")
        XCTAssertEqual(try place(take("voice.wav")), "“voice.wav” is a sound and has no picture. Open it with Inspect original.")
        XCTAssertEqual(try place(nil), "This item came without a separate file of the new take. An agent must add it.")
        XCTAssertEqual(try place(.unversionedAttachment("take".opaqueID, "take.mp4", fixtureDigest)),
                       "Not checked. The server did not supply the held attachment version.")
        let long = try XCTUnwrap(place(take(String(repeating: "long ", count: 60) + "end.bin")))
        XCTAssertTrue(long.count < 130 && long.contains("end.bin”"), long)
    }

    /// An animated picture moves by itself. Only a card with a video has a player.
    func testOnlyACardWithAVideoHasAPlayer() throws {
        let scope = MediaOriginal.Target(project: "p".opaqueID, round: "r".opaqueID, item: "i".opaqueID, target: "t".opaqueID)
        func hasPlayer(_ name: String, loop: Bool?) throws -> Bool {
            let schema = try wire(["layout": loop.map { ["loop": $0] } ?? [:]])
            return MediaPieces([.managed("file".opaqueID, scope, name, 1, fixtureDigest, 1)], item: .null, schema: schema).hasPlayer
        }
        XCTAssertEqual(try [hasPlayer("walk.gif", loop: nil), hasPlayer("card.png", loop: false), hasPlayer("take.mp4", loop: true)], [false, false, false])
        XCTAssertEqual(try [hasPlayer("trailer.mp4", loop: nil), hasPlayer("trailer.mov", loop: false)], [true, true])
    }

    func testStillPicturesStandInOneRowWhileTheyFit() {
        func columns(_ width: CGFloat, _ pictures: Int, still: Bool = true) -> Int {
            TakePlan(room: CGSize(width: width, height: 700), pictures: pictures, panelHeight: 120, scale: 1, inOneRow: still).columns
        }
        XCTAssertEqual([columns(828, 1), columns(828, 2), columns(828, 3), columns(828, 4)], [1, 2, 3, 4])
        XCTAssertEqual([columns(600, 4), columns(1_300, 8), columns(828, 0)], [2, 2, 1])
        XCTAssertEqual(columns(1_300, 4, still: false), 2, "Moving takes keep two columns")
    }

    /// Two choices with one name would let the owner approve another picture than the one that the button names.
    func testCandidatesGoByTheirFileNamesOnlyWhenThoseTellThemApart() {
        let numbers = ["Candidate 1", "Candidate 2"], oils = "Old master oils.png"
        func names(_ files: String...) -> [String] { TakeKind.names(of: 2, files.enumerated().map { ($0, $1) }) }
        XCTAssertEqual(names(oils, "Painted theater.png"), ["Old master oils", "Painted theater"])
        XCTAssertEqual(TakeKind.names(of: 2, [(1, "Painted theater.png"), (0, oils)]), ["Old master oils", "Painted theater"])
        for other in [oils, "old Master oils.jpg", "goblin-oils-qwen-s2_00001_.png", "front.png", "Painted theater.mp4", "Look 2.png"] {
            XCTAssertEqual(names(oils, other), numbers, other)
        }
        XCTAssertEqual(names(oils), numbers, "A candidate without a picture")
        XCTAssertEqual(TakeKind.names(of: 2, [(0, oils), (1, "Painted theater.png"), (1, "Second page.png")]), numbers, "A candidate with two pictures")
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
