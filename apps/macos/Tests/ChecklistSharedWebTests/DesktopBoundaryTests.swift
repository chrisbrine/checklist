import ChecklistTransport
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class DesktopBoundaryTests: XCTestCase {
    let project = DesktopProject(id: "p", name: "Project")
    let path = "/v1/workspace?surface=requests&project_id=p1_70&owner_inbox_kind=media&limit=50"
    let bytes = Data("verified!".utf8)
    let secret = "private-native-canary"

    private func reads(_ view: String = "one") -> DesktopReads {
        let digest = bytes.sha256
        let file = #""version":"1","sha256":"\#(digest)""#
        return DesktopReads(project: project, view: view) { [secret] query in
            XCTAssertEqual(query.projectID, "p")
            XCTAssertEqual(query.scopeGeneration, view)
            XCTAssertTrue(query.reusable)
            let body: String
            switch query.path.last {
            case "workspace":
                body = """
                {"rows":[{"project_id":"p","round_id":"r","id":"i","target_id":"t",
                "originals":[{"reference_id":"f","size":"9",\(file)}]}],"next_cursor":"\(secret)"}
                """
            case "attachments":
                body = #"{"rows":[{"project_id":"p","task_id":"t","id":"a",\#(file),"preview":{\#(file)}}]}"#
            default:
                body = #"{"item":{"icon":{"object_id":"pic",\#(file)}}}"#
            }
            return (Data("{\"data\":\(body),\"event_cursor\":\"\(secret)\"}".utf8), secret)
        }
    }

    private func location(_ route: String) throws -> URL {
        let base = "checklist-app://localhost/v1/web/projects/p1_70/"
        return try XCTUnwrap(URL(string: "\(base)\(route)?object_version=1&sha256=\(bytes.sha256)"))
    }

    func testNoPrivateFieldsInNestedProjections() async throws {
        for key in ["key", "admission", "signature", "pairing_code", "authorization", "secret", "bearer", "cookie",
                    "challenge", "observed_context_token", "transfer", "signed_url", "unrecognized"] {
            let service = DesktopReads(project: project, view: "one") { [secret] _ in
                (Data(#"{"data":{"rows":[{"project_id":"p","review":{"\#(key)":"\#(secret)"}}]}}"#.utf8), nil)
            }
            let reply = try await service.read(path, validator: "")
            let sent = try JSONDecoder().decode(WatchValue.self, from: Data(XCTUnwrap(reply["body"] as? String).utf8))
            XCTAssertEqual(sent["data"]["rows"], .array([.object(["project_id": .string("p"), "review": .object([:])])]), "Sent \(key)")
        }
    }

    func testCurrentProjectScopedReadsAndValidators() async throws {
        let service = reads()
        let initial = try await service.read(path, validator: "")
        let tag = try XCTUnwrap(initial["etag"] as? String)
        let unchanged = try await service.read(path, validator: tag)
        XCTAssertEqual(unchanged["status"] as? Int, 304)
        XCTAssertNil(unchanged["body"])
        let different = try await reads("other").read(path, validator: tag)
        XCTAssertEqual(different["status"] as? Int, 200)
        let icon = try await service.read("/v1/projects/p1_70", validator: tag)
        XCTAssertNotEqual(icon["etag"] as? String, tag)
        for message in [initial, unchanged, different, icon, try project.bootstrap(sequence: 9),
                        project.capabilities(view: "one", selection: "i", place: "")] {
            XCTAssertFalse(String(describing: message).contains(secret))
        }
        for bad in [path + "&cursor=raw", path + "&project_id=p1_70", "/v1/projects/p1_71", "/v1/agents",
                    "/v1/commands/media_decide", "/v1/projects/p1_%37%30", "https://example.org/"] {
            do { _ = try await service.read(bad, validator: ""); XCTFail("Read \(bad)") }
            catch { XCTAssertFalse(String(describing: error).contains(secret)) }
        }
    }

    func testOnlyDisplayedObjectsServeAndRevoke() async throws {
        let service = reads()
        let files = DesktopFiles(reads: service) { [bytes] key, size in
            try VerifiedAsset(key: key, version: 1, expectedSize: size ?? 9, bytes: bytes)
        }
        do { _ = try await files.open(location("media/r/i/t/f")); XCTFail("Opened before display") }
        catch { XCTAssertEqual(error as? WatchIssue, .denied) }
        for address in [path, "/v1/projects/p1_70", "/v1/projects/p1_70/tickets/t/attachments"] {
            _ = try await service.read(address, validator: "")
        }
        let routes = ["icon/pic", "media/r/i/t/f", "tickets/t/attachments/a/original", "tickets/t/attachments/a/preview"]
        for route in routes {
            let handle = try await files.open(location(route))
            let asset = try files.asset(handle)
            for range in [nil, "bytes=0-1", "bytes=-9"] {
                let reply = asset.response(range)
                XCTAssertFalse(String(describing: reply.headers).contains(secret))
                XCTAssertFalse(String(decoding: reply.body, as: UTF8.self).contains(secret))
            }
            XCTAssertEqual(asset.response(nil).body, bytes)
            files.release(handle)
            XCTAssertThrowsError(try files.asset(handle))
        }
        let id = try await files.open(location("icon/pic"))
        files.invalidate()
        XCTAssertThrowsError(try files.asset(id))
        let replacement = try await files.open(location("icon/pic"))
        files.close()
        XCTAssertThrowsError(try files.asset(replacement))
    }

    func testCloseCancelsLateVerifiedBytes() async throws {
        let service = reads()
        _ = try await service.read(path, validator: "")
        let files = DesktopFiles(reads: service) { [bytes] key, _ in
            try await Task.sleep(for: .milliseconds(100))
            return try VerifiedAsset(key: key, version: 1, expectedSize: 9, bytes: bytes)
        }
        let pending = Task { try await files.open(location("media/r/i/t/f")) }
        try await Task.sleep(for: .milliseconds(25))
        files.close()
        do { _ = try await pending.value; XCTFail("Published a late result") }
        catch { XCTAssertEqual(error as? WatchIssue, .denied) }
    }
}
