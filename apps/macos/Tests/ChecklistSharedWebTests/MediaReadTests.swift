import ChecklistTransport
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class MediaReadTests: XCTestCase {
    private let root = "/v1/projects/p1_70/media/"

    private func encode(_ json: String) -> String {
        Data(json.utf8).base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }

    func testAllOwnerMediaAddressesAndClosedArguments() throws {
        let filter = encode(#"{"dispositions":["accepted"],"same_as":{"item_id":"i","field_ids":["a"]},"sort":[{"key":"order"}]}"#)
        let paths = [
            "types?limit=50&cursor=abc_", "rounds?state=earlier&type_id=looks&limit=1&cursor=abc-",
            "rounds/r?directions=abc_", "rounds/r?tickets=abc-", "rounds/r/items?filter=\(filter)&limit=50&cursor=abc_",
            "rounds/r/counts?filter=\(filter)&item_id=i", "rounds/r/items/i",
            "rounds/r/items/i/examples?match=\(encode(#"["style"]"#))&cursor=abc_&limit=8",
        ]
        for path in paths {
            let route = try NativeProjection.route(root + path)
            XCTAssertEqual("/" + route.path.joined(separator: "/"), "/v1/owner/web" + root + path.prefix(while: { $0 != "?" }))
            XCTAssertFalse(route.plainText)
            XCTAssertThrowsError(try NativeProjection.route(root + path + (path.contains("?") ? "&" : "?") + "method=write"))
        }
        for name in ["draft", "open", "live", "earlier", "closed", "canceled", "archived"] {
            XCTAssertNoThrow(try NativeProjection.route(root + "rounds?state=" + name))
        }
    }

    func testRefuseOtherRoutesParametersAndCommands() {
        let paths = [
            "rounds/../items", "rounds/%2e", "rounds/r/items/%2F", "rounds/r/items/i/examples/extra", "types/other",
            "types?limit=0", "rounds?state=deleting", "rounds?state=live&state=live", "rounds?type_id=",
            "rounds/r?directions=ab&tickets=ab", "rounds/r?cursor=ab", "rounds/r?tickets=%41", "rounds/r?directions=a=",
            "types?cursor=" + String(repeating: "a", count: 4097), "rounds/r/items?view=e30", "rounds/r/items?limit=51",
            "rounds/r/items?limit=01", "rounds/r/counts?cursor=abc", "rounds/r/counts?item_id=ä", "rounds/r/items/i?limit=1",
            "rounds/r/items/i/examples?limit=9", "rounds/r/items/i/examples?match=e30", "rounds/r/items?filter=e31",
            "rounds/r/items?filter=e30=", "rounds/r/items?filter=e3%30", "rounds/r/items?filter=" + encode(#"{"other":1}"#),
            "rounds/r/items?filter=" + encode(#"{"columns":["a","a"]}"#), "rounds/r/counts?filter=" + encode(#"{"has_note":false}"#),
            "rounds/r/items/i/examples?match=" + encode(#"["a","b","c","d"]"#), "rounds/r/items?filter=W10",
            "rounds/r/items/i/decide", "rounds/r/publish", "rounds/r/close", "admin", "commands/media_decide",
        ]
        for path in paths { XCTAssertThrowsError(try NativeProjection.route(root + path), path) }
        for name in ["media_decide", "media_round_publish", "media_context_approve", "media_bulk_decide", "media_round_delete"] {
            XCTAssertThrowsError(try NativeProjection.route("/v1/commands/" + name))
            let values = ["operation": name, "view": "v", "number": "1", "version": "1"]
            XCTAssertThrowsError(try DesktopRequest(values, view: "v", after: 0))
        }
    }

    func testFilterAndRequestByteBudgets() throws {
        let path = root + "rounds/r/items?filter="
        let padded = "{}" + String(repeating: " ", count: 8190)
        XCTAssertNoThrow(try NativeProjection.route(path + encode(padded)))
        XCTAssertThrowsError(try NativeProjection.route(path + encode(padded + " ")))
        let legal = ["operation": "read", "path": path + encode(padded), "validator": "", "view": "v", "version": "1", "number": "1"]
        XCTAssertNoThrow(try DesktopRequest(legal, view: "v", after: 0))
        let long = root + "rounds/r/items?filter=" + encode(padded) + "&cursor=" + String(repeating: "a", count: 4096)
        XCTAssertThrowsError(try NativeProjection.route(long.replacingOccurrences(of: "/r/", with: "/" + String(repeating: "%C3%A9", count: 256) + "/")))
    }

    func testScopedNestedContinuationsAndRefusalOfForeignReads() async throws {
        let service = DesktopReads(project: .init(id: "p", name: "Desk"), view: "v") { query in
            XCTAssertEqual(query.path.last, "r")
            if let name = query.arguments.first?.name { XCTAssertEqual(query.arguments.first?.value, "secret-" + name) }
            let data = """
            {"data":{"item":{"summary":{"id":"r","project_id":"p","task":{"id":"id","key":"EX-1"}},
            "more_directions":"secret-directions","result":{"more_tickets":"secret-tickets"}}}}
            """
            return (Data(data.utf8), nil)
        }
        let path = root + "rounds/r"
        let response = try await service.read(path, validator: "")
        let body = try XCTUnwrap(response["body"] as? String)
        XCTAssertFalse(body.contains("secret"))
        let item = try JSONDecoder().decode(WatchValue.self, from: Data(body.utf8))["data"]["item"]
        let directions = try XCTUnwrap(item["more_directions"].string)
        let tickets = try XCTUnwrap(item["result"]["more_tickets"].string)
        _ = try await service.read(path + "?directions=" + directions, validator: "")
        _ = try await service.read(path + "?tickets=" + tickets, validator: "")
        for bad in [path + "?directions=" + tickets, path + "?tickets=unissued", root + "rounds/s?tickets=" + tickets,
                    "/v1/projects/p1_71/media/types", "/v1/commands/media_decide"] {
            do { _ = try await service.read(bad, validator: ""); XCTFail(bad) } catch {}
        }
    }

    func testOnlyOldestCursorExpiresAndRestartsWithoutRevokingProject() throws {
        var projection = DesktopProjection()
        let address = root + "rounds/r/items"
        let route = try NativeProjection.route(address)
        let query = ProjectionQuery(route.path, projectID: "p", scopeGeneration: "view")
        var handles = [String]()
        for number in 0...512 {
            let reply = #"{"data":{"next_cursor":"page-\#(number)"}}"#
            let value = try projection.project(Data(reply.utf8), query: query)
            handles.append(try value.requiredText("next_cursor"))
        }
        let oldest = try NativeProjection.route(address + "?cursor=" + handles[0])
        XCTAssertThrowsError(try projection.resolve(oldest)) { error in
            XCTAssertEqual(error as? ClientError, .refused(status: 409, code: "CURSOR_RESET"))
        }
        for index in [1, 255, 511, 512] {
            let next = try NativeProjection.route(address + "?cursor=" + handles[index])
            XCTAssertEqual(try projection.resolve(next).first?.value, "page-\(index)")
        }
    }
}
