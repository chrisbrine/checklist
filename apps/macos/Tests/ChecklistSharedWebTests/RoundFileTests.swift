import ChecklistTransport
import XCTest
@testable import ChecklistSharedWeb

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
            default:
                let rows = query.arguments.isEmpty ? row : ""
                body = #"{"project_id":"p","parent_id":"r","rows":[\#(rows)]}"#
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

    private func pagedFiles() -> DesktopFiles {
        let digest = bytes.sha256
        let reads = DesktopReads(project: .init(id: "p", name: "Desk"), view: "v") { query in
            let more = query.arguments.contains { $0.name == "cursor" }
            let rows = (more ? 50..<60 : 0..<50).map { number in
                """
                {"project_id":"p","id":"i\(number)","round_id":"r","target_id":"t",
                 "originals":[{"reference_id":"f","version":"1","sha256":"\(digest)","size":"9","filename":"art.png"}]}
                """
            }.joined(separator: ",")
            let page = """
            {"data":{"project_id":"p","parent_id":"r","rows":[\(rows)],"has_more":\(!more),
            "next_cursor":\(more ? "null" : "\"next-page\"")}}
            """
            return (Data(page.utf8), "tag")
        }
        return DesktopFiles(reads: reads) { [bytes] key, size in
            try VerifiedAsset(key: key, version: 1, expectedSize: size ?? 0, bytes: bytes)
        }
    }

    func testItem57RemainsInspectableAcrossFirstPageRefreshUntilListChanges() async throws {
        let files = pagedFiles()
        defer { files.close() }
        let first = try await files.reads.read(root, validator: "")
        let body = try XCTUnwrap(first["body"] as? String)
        let data = try JSONDecoder().decode(WatchValue.self, from: Data(body.utf8))
        let cursor = try data["data"].requiredText("next_cursor")
        _ = try await files.reads.read(root + "?cursor=" + cursor, validator: "")
        let original = try url("r/i57/t/f")
        let held = try await files.open(original)
        let fields = ["round": "r", "item": "i57", "target": "t", "reference": "f"]
        for validator in ["", try XCTUnwrap(first["etag"] as? String)] {
            let response = try await files.reads.read(root, validator: validator)
            XCTAssertEqual(response["status"] as? Int, validator.isEmpty ? 200 : 304)
            let media = await files.reads.media
            XCTAssertNoThrow(try media.inspect(fields, project: "p"))
            let checked = try await files.checkedAsset(held)
            XCTAssertEqual(checked.bytes, bytes)
            _ = try await files.open(original)
        }
        // Even an identical service cursor is scoped to the filter and page size.
        _ = try await files.reads.read(root + "?limit=50", validator: "")
        let changed = await files.reads.media
        XCTAssertThrowsError(try changed.inspect(fields, project: "p"))
        do { _ = try await files.checkedAsset(held); XCTFail("Expired list") } catch {}
        do { _ = try await files.open(original); XCTFail("Unlisted file") } catch {}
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
        let files = fixture()
        defer { files.close() }
        _ = try await files.reads.read(root, validator: "")
        let original = try url("r/i/t/f")
        let expired = try await files.open(original)
        files.expire(at: .now + .seconds(61))
        XCTAssertThrowsError(try files.asset(expired))
        let held = try await files.open(original)
        _ = try await files.reads.read(root + "?limit=1", validator: "")
        do { _ = try await files.checkedAsset(held); XCTFail("Used old handle") } catch {}
        do { _ = try await files.open(original); XCTFail("Reopened removed item") } catch {}
    }
}
