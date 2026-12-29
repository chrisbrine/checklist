@testable import ChecklistMediaTestFixtures
import ChecklistTransport
import XCTest
@testable import ChecklistSharedWeb

private actor RoundPages {
    private var numbers = [Int]()
    private var next: String?

    func show(_ numbers: [Int], next: String? = nil) {
        self.numbers = numbers
        self.next = next
    }

    func read(_ query: ProjectionQuery, digest: String) -> (Data, String?) {
        if let round = query.path.last, round != "items" {
            let header = #"{"data":{"item":{"summary":{"id":"\#(round)","project_id":"p"}}}}"#
            return (Data(header.utf8), nil)
        }
        let rows = numbers.map { number in
            """
            {"project_id":"p","id":"i\(number)","round_id":"r","target_id":"t",
            "originals":[{"reference_id":"f","version":"1","sha256":"\(digest)","size":"9","filename":"art.png"}]}
            """
        }.joined(separator: ",")
        let cursor = next.map { "\"\($0)\"" } ?? "null"
        let page = """
        {"data":{"project_id":"p","parent_id":"r","rows":[\(rows)],"has_more":\(next != nil),"next_cursor":\(cursor)}}
        """
        let data = Data(page.utf8)
        return (data, data.sha256)
    }
}

@MainActor
final class RoundFileTests: XCTestCase {
    private let bytes = Data("verified!".utf8)
    private let root = "/v1/projects/p1_70/media/rounds/r/items"

    private func url(_ parts: String, project: String = "p1_70", version: Int = 1) throws -> URL {
        let path = "checklist-app://localhost/v1/web/projects/" + project + "/media/"
        return try XCTUnwrap(URL(string: path + parts + "?object_version=\(version)&sha256=\(bytes.sha256)"))
    }

    private func fixture() -> DesktopFiles {
        let file = #""size":"9","version":"1","sha256":"\#(bytes.sha256)","filename":"take.png""#
        let reads = DesktopReads(project: .init(id: "p", name: "Desk"), view: "v") { query in
            let row = """
            {"project_id":"p","id":"i","round_id":"r","target_id":"t","disposition":"accepted",
            "originals":[{"reference_id":"f",\(file)},{"reference_id":"sheet","reference":{"label":"Model sheet","place":1},\(file)}]}
            """
            let example = """
            {"project_id":"p","id":"decision","round_id":"old","item_id":"past","target_id":"winner",
            "originals":[{"reference_id":"example",\(file)}]},
            {"project_id":"p","id":"quote","round_id":"old","item_id":"caption","target_id":"words",
            "texts":[{"label":"Caption","text":"Lantern","truncated":true}],"originals":[]}
            """
            let body: String
            switch query.path.last {
            case "i": body = #"{"item":{"summary":\#(row)}}"#
            case "r", "s": body = #"{"item":{"summary":{"id":"\#(query.path.last!)","project_id":"p"}}}"#
            case "examples": body = #"{"project_id":"p","parent_id":"r","rows":[\#(example)]}"#
            default: body = #"{"project_id":"p","parent_id":"r","rows":[\#(row)]}"#
            }
            return (Data("{\"data\":\(body)}".utf8), nil)
        }
        return DesktopFiles(reads: reads) { [bytes] key, size in
            if case .media(let round, _, _, _) = key.source, round.rawValue == "old" {
                XCTAssertEqual(key.example?.decision, "decision")
                XCTAssertEqual(key.example?.round, "r")
            }
            return try VerifiedAsset(key: key, version: 1, expectedSize: size ?? 0, bytes: bytes)
        }
    }

    func testApprovedExampleAndHandleSurviveRefreshOnlyWithinRound() async throws {
        let files = fixture()
        defer { files.close() }
        let rounds = "/v1/projects/p1_70/media/rounds/"
        for path in [rounds + "r", root, root + "/i/examples"] {
            _ = try await files.reads.read(path, validator: "")
        }
        let path = try url("old/past/winner/example")
        let held = try await files.open(path)
        _ = try await files.reads.read(rounds + "r", validator: "")
        _ = try await files.reads.read(root, validator: "")
        let example = ["round": "old", "item": "past", "target": "winner", "reference": "example"]
        let same = await files.reads.media
        XCTAssertNoThrow(try same.inspect(example, project: "p"))
        let checked = try await files.checkedAsset(held)
        XCTAssertEqual(checked.bytes, bytes)
        files.release(held)
        let reopened = try await files.open(path)
        _ = try await files.reads.read(rounds + "s", validator: "")
        let other = await files.reads.media
        XCTAssertThrowsError(try other.inspect(example, project: "p"))
        do { _ = try await files.checkedAsset(reopened); XCTFail("Cross-round example") } catch {}
        do { _ = try await files.open(path); XCTFail("Cross-round original") } catch {}
    }

    private func pagedFiles(_ pages: RoundPages) -> DesktopFiles {
        let digest = bytes.sha256
        let reads = DesktopReads(project: .init(id: "p", name: "Desk"), view: "v") { query in
            await pages.read(query, digest: digest)
        }
        return DesktopFiles(reads: reads) { [bytes] key, size in
            try VerifiedAsset(key: key, version: 1, expectedSize: size ?? 0, bytes: bytes)
        }
    }

    private func filter(_ json: String) -> String {
        Data(json.utf8).base64EncodedString().replacingOccurrences(of: "=", with: "")
            .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
    }

    private var waiting: String {
        filter(#"{"dispositions":["pending"],"sort":[{"key":"order","order":"ascending"}]}"#)
    }

    private func inspect(_ number: Int, in files: DesktopFiles) async throws {
        let media = await files.reads.media
        let fields = ["round": "r", "item": "i\(number)", "target": "t", "reference": "f"]
        XCTAssertEqual(try media.selection(fields).1, fields["item"])
        XCTAssertEqual(try media.inspect(fields, project: "p").id, "closer_look")
        let handle = try await files.open(url("r/i\(number)/t/f"))
        let verified = try await files.checkedAsset(handle)
        XCTAssertEqual(verified.bytes, bytes)
        files.release(handle)
    }

    private func continuation(_ reply: Wire) throws -> String {
        let body = try XCTUnwrap(reply["body"] as? String)
        let data = try JSONDecoder().decode(WatchValue.self, from: Data(body.utf8))
        return try data["data"].requiredText("next_cursor")
    }

    func testWaitingPageTwoSurvivesCharacterPickerAndUnchangedRefresh() async throws {
        let pages = RoundPages()
        let files = pagedFiles(pages)
        defer { files.close() }
        _ = try await files.reads.read("/v1/projects/p1_70/media/rounds/r", validator: "")
        let cards = root + "?filter=\(waiting)&limit=50"
        let all = filter(#"{"sort":[{"key":"order","order":"ascending"}]}"#)
        await pages.show(Array(0..<50), next: "next-page")
        let first = try await files.reads.read(cards, validator: "")
        let cursor = try continuation(first)
        // A disjoint second page makes sure the picker cannot authorize i57 for Cards.
        let picker = root + "?filter=\(all)&limit=50"
        let other = try await files.reads.read(picker, validator: "")
        let pickerCursor = try continuation(other)
        XCTAssertNotEqual(cursor, pickerCursor)
        await pages.show([60])
        _ = try await files.reads.read(picker + "&cursor=" + pickerCursor, validator: "")
        await pages.show(Array(50..<60))
        _ = try await files.reads.read(cards + "&cursor=" + cursor, validator: "")
        let original = try url("r/i57/t/f")
        await pages.show(Array(0..<50), next: "next-page")
        for validator in ["", try XCTUnwrap(first["etag"] as? String)] {
            let held = try await files.open(original)
            let response = try await files.reads.read(cards, validator: validator)
            XCTAssertEqual(response["status"] as? Int, validator.isEmpty ? 200 : 304)
            let checked = try await files.checkedAsset(held)
            XCTAssertEqual(checked.bytes, bytes)
            files.release(held)
            for number in [51, 53, 55, 57, 59] { try await inspect(number, in: files) }
        }
        let stale = try await files.open(original)
        await pages.show(Array(0..<50), next: "different-page")
        _ = try await files.reads.read(root + "?limit=50&filter=\(waiting)", validator: "")
        let changed = await files.reads.media
        XCTAssertNil(changed.item("i57".opaqueID))
        do { _ = try await files.checkedAsset(stale); XCTFail("Expired list") } catch {}
        do { _ = try await files.open(original); XCTFail("Unlisted file") } catch {}
        try await inspect(60, in: files)
    }

    func testCardsRefreshKeepsDirectionsUntilRoundChanges() async throws {
        let pages = RoundPages()
        let files = pagedFiles(pages)
        defer { files.close() }
        let rounds = "/v1/projects/p1_70/media/rounds/"
        _ = try await files.reads.read(rounds + "r", validator: "")
        let cards = root + "?filter=\(waiting)&limit=50"
        let group = filter(#"{"same_as":{"item_id":"i1","field_ids":["character","animation_label"]}}"#)
        let directions = root + "?filter=\(group)&limit=50"
        await pages.show([1])
        _ = try await files.reads.read(cards, validator: "")
        await pages.show([1, 2, 3])
        _ = try await files.reads.read(directions, validator: "")
        let held = try await files.open(url("r/i2/t/f"))
        await pages.show([1])
        _ = try await files.reads.read(cards, validator: "")
        let checked = try await files.checkedAsset(held)
        XCTAssertEqual(checked.bytes, bytes)
        for number in 1...3 { try await inspect(number, in: files) }
        _ = try await files.reads.read(rounds + "s", validator: "")
        _ = try await files.reads.read(directions, validator: "")
        let changed = await files.reads.media
        for id in ["i1", "i2", "i3"] { XCTAssertNil(changed.item(id.opaqueID)) }
        do { _ = try await files.open(url("r/i2/t/f")); XCTFail("Previous round") } catch {}
    }

    func testNinthListEvictsOnlyLeastRecentlyReadQuery() async throws {
        let pages = RoundPages()
        let files = pagedFiles(pages)
        defer { files.close() }
        _ = try await files.reads.read("/v1/projects/p1_70/media/rounds/r", validator: "")
        for limit in [1, 2, 3, 4, 5, 6, 7, 8, 1, 9] {
            await pages.show(limit == 1 ? [1] : [0, limit])
            _ = try await files.reads.read(root + "?limit=\(limit)", validator: "")
        }
        let media = await files.reads.media
        XCTAssertNil(media.item("i2".opaqueID))
        for number in [0, 1, 3, 9] { try await inspect(number, in: files) }
        do { _ = try await files.open(url("r/i2/t/f")); XCTFail("Evicted file") } catch {}
    }

    func testListDetailAndApprovedExamplesGiveOnlyExactFiles() async throws {
        let files = fixture()
        defer { files.close() }
        _ = try await files.reads.read(root + "/i", validator: "")
        let detail = try await files.open(url("r/i/t/f"))
        XCTAssertEqual(try files.asset(detail).bytes, bytes)
        _ = try await files.reads.read(root, validator: "")
        _ = try await files.reads.read(root + "/i/examples", validator: "")
        for path in ["r/i/t/f", "r/i/t/sheet", "old/past/winner/example"] {
            let handle = try await files.open(url(path))
            XCTAssertEqual(try files.asset(handle).bytes, bytes)
            files.release(handle)
            XCTAssertThrowsError(try files.asset(handle))
        }
        for other in try [url("r/i/t/other"), url("r/i/t/f", project: "p1_71"), url("r/i/t/f", version: 2),
                          url("r/i/wrong/f"), url("old/i/winner/example"), url("old/past/winner/f")] {
            do { _ = try await files.open(other); XCTFail("Opened unrelated original") } catch {}
        }
        let media = await files.reads.media
        let look = try media.inspect(["round": "r", "item": "i", "target": "t", "reference": "sheet"], project: "p")
        if case .inspect(let targets) = look { XCTAssertEqual(targets.count, 1) } else { XCTFail("No inspection") }
        XCTAssertThrowsError(try media.inspect(["round": "r", "item": "i", "target": "t", "reference": "other"], project: "p"))
    }

    func testTextOnlyExampleIsComparisonOnlyAndCannotOpenAFile() async throws {
        let files = fixture()
        defer { files.close() }
        _ = try await files.reads.read(root + "/i/examples", validator: "")
        let media = await files.reads.media
        var args = ["round": "old", "item": "caption", "target": "words", "reference": ""]
        guard case .inspect(let texts) = try media.inspect(args, project: "p") else { return XCTFail("No inspection") }
        let target = try XCTUnwrap(texts.first)
        XCTAssertTrue(target.comparisonOnly)
        XCTAssertEqual(target.inlineText, "Lantern")
        XCTAssertEqual(target.name, "Caption (excerpt)")
        XCTAssertNil(target.key)
        args["reference"] = "example"
        XCTAssertThrowsError(try media.inspect(args, project: "p"))
    }

    func testExpiredAndNoLongerListedHandlesFailClosed() async throws {
        let pages = RoundPages()
        let files = pagedFiles(pages)
        await pages.show([1])
        defer { files.close() }
        _ = try await files.reads.read(root, validator: "")
        let original = try url("r/i1/t/f")
        let expired = try await files.open(original)
        files.expire(at: .now + .seconds(61))
        XCTAssertThrowsError(try files.asset(expired))
        let held = try await files.open(original)
        await pages.show([])
        _ = try await files.reads.read(root, validator: "")
        do { _ = try await files.checkedAsset(held); XCTFail("Used old handle") } catch {}
        do { _ = try await files.open(original); XCTFail("Reopened removed item") } catch {}
    }
}
