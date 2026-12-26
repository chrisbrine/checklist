import ChecklistStyle
import ChecklistTransport
import XCTest
@testable import ChecklistMedia

@MainActor
final class MediaRoundFormTests: XCTestCase {
    func testNativeRoundFormsIncludeReworkItemOnSecondPage() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/queries/media_round_header":
                OwnerFixture.respond(reply, data: ["project_id": "p", "id": "r", "state": "open"])
            case "/v1/queries/media_item_page":
                let more = request.query?.contains("cursor=second") == true
                let rows = (more ? 50..<60 : 0..<50).map {
                    ["id": "item-\($0)", "disposition": $0 == 57 ? "changes_requested" : "pending"]
                }
                var data: [String: Any] = ["round_id": "r", "rows": rows, "has_more": !more]
                if !more { data["next_cursor"] = "second" }
                OwnerFixture.respond(reply, data: data)
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let workspace = MediaWorkspace(project: "p", client: fixture.client, configuration: .init(types: []), openTicket: { _ in })
            for option in [MediaRoundSheet.bulk, .rework, .successor] {
                let view = try await workspace.form(option, round: "r", item: nil, done: {})
                let form = try XCTUnwrap(view as? MediaRoundForm)
                XCTAssertEqual(form.option, option)
                XCTAssertEqual(form.rows.count, 60)
                let late = try XCTUnwrap(form.rows.first { $0.id == "item-57" })
                XCTAssertEqual(late.record["disposition"].string, "changes_requested")
            }
        }
    }
}
