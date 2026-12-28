import ChecklistTransport
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceMediaLifecycle

extension RoundService {
    func resultRead(_ path: String) -> [String: Any]? {
        switch path {
        case "/v1/projects/p/tickets/ticket":
            return ["id": "ticket", "project_id": "p", "key": "ART-1"]
        case "/v1/projects/p/tickets/B":
            return ["id": "B", "project_id": options.values.contains(.wrongProject) ? "wrong" : "p", "key": "ART-2"]
        case "/v1/queries/media_decision_list":
            return ["round_id": "round", "decisions": [["id": "before", "project_id": "p", "round_id": "round",
                    "item_id": "item-1", "disposition": "accepted"],
                    ["id": "unchanged", "project_id": "p", "round_id": "round",
                     "item_id": "item-0", "disposition": "accepted"]], "has_more": false]
        case "/v1/queries/media_item_get":
            return ["project_id": "p", "round_id": "round", "id": "item-1", "published": true, "revision": 2,
                    "target": ["id": "target-1", "review_basis_signature": fixtureDigest],
                    "decision": ["id": "withdrawal", "item_id": "item-1", "project_id": "p", "round_id": "round",
                                 "disposition": "withdrawn", "review_basis_signature": fixtureDigest]]
        default: return nil
        }
    }
}

extension MediaLifecycleTests {
    func testWithdrawalConfirmsOnlyTheOriginalRecipientAfterUnlinking() async throws {
        for clearAll in [false, true] {
            let service = RoundService()
            service.options.add(.withdrawal)
            if clearAll { service.options.add(.noLinks) }
            let fixture = try service.fixture()
            try await fixture.withSession { _ in
                let desk = makeDesk(fixture.client, place: .send_result)
                let page = try await desk.read()
                XCTAssertTrue(page.json.contains("send_result"))
                desk.confirm = { _, message in
                    XCTAssertTrue(message.contains("Send to ART-2"), message)
                    XCTAssertTrue(message.contains("Decision withdrawn"))
                    XCTAssertFalse(message.contains("ART-1"))
                    return true
                }
                fixture.device.permit()
                _ = try await desk.propose("send_result")
                XCTAssertEqual(service.sends.values, ["media_round_send_result"])
            }
        }
    }

    func testPreviousDestinationMustStillBelongToProjectAtSigning() async throws {
        let service = RoundService()
        service.options.add(.withdrawal)
        let fixture = try service.fixture { service.options.add(.wrongProject) }
        try await fixture.withSession { _ in
            let desk = makeDesk(fixture.client, place: .send_result)
            _ = try await desk.read()
            fixture.device.permit()
            let result = try await desk.propose("send_result")
            XCTAssertTrue(result.json.contains("stale"))
            XCTAssertTrue(service.sends.values.isEmpty)
        }
    }
}
