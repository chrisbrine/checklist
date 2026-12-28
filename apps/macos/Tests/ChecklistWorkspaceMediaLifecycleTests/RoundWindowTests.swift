import ChecklistTransport
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceMediaLifecycle

extension RoundService {
    var supersededOperation: [String: Any] {
        let parts: [[String: Any]] = [0, 1].map { index in
            var part: [String: Any] = [
                "id": chunks[index], "command_id": reserved[index], "items": [["item_id": "item-\(index)"]],
                "state": "superseded", "successor_operation_ids": [replacement],
            ]
            if index == 0, options.values.contains(.withReceipt) {
                part["receipt"] = ["state": "failed", "error": ["code": "TARGET_CHANGED"]]
            }
            return part
        }
        return ["id": groupID, "project_id": "p", "round_id": "round", "action": ["disposition": "accepted"],
                "chunk_results": parts, "counts": ["uncommitted": 0, "superseded": 2]]
    }
}

extension MediaLifecycleTests {
    func lostApply() -> RoundService {
        let service = RoundService()
        service.lookupAvailable.add(false)
        service.lose.add("media_bulk_apply")
        service.options.add(.missedApply)
        return service
    }

    func preparedDesk(_ fixture: OwnerFixture) async throws -> MediaLifecycleDesk {
        let desk = makeDesk(fixture.client)
        _ = try await desk.read()
        var selection = form
        selection["mode"] = "all"
        _ = try await desk.draft("preview_group", values: selection)
        fixture.device.permit(2)
        let prepared = try await desk.propose("prepare_group")
        XCTAssertTrue(prepared.json.contains("resume_group"), prepared.json)
        return desk
    }

    func testMissingApplySurvivesAnotherWindowsDoneAndReplacement() async throws {
        try await verifyWindows(replace: false)
        try await verifyWindows(replace: true)
    }

    private func verifyWindows(replace: Bool) async throws {
        let service = lostApply()
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let loader = makeDesk(fixture.client)
            _ = try await loader.read()
            let origin = try await preparedDesk(fixture)
            let other = makeDesk(fixture.client)
            let stale = makeDesk(fixture.client)
            _ = try await other.read()
            _ = try await stale.read()
            let pending = try await origin.propose("resume_group")
            XCTAssertTrue(pending.json.contains("check_receipt"), pending.json)
            if replace {
                var fields = form
                fields["operation"] = service.replacement
                let change = try await loader.draft("load_operation", values: fields)
                XCTAssertTrue(change.json.contains(service.replacement), change.json)
            }
            let done = try await other.draft("back", values: ["section": "group"])
            XCTAssertTrue(done.json.contains("check_receipt"), done.json)
            service.lookupAvailable.add(true)
            service.options.add(.ambiguous)
            fixture.device.permit(2)
            let refused = try await stale.propose("resume_group")
            XCTAssertFalse(refused.json.contains("resume_group"), refused.json)
            XCTAssertEqual(service.posted.values, [service.reserved[0]])
            for desk in [origin, other, stale, loader] { desk.end() }
            service.options.add(.relinked)
            service.changes.add(10)
            try await reopened(fixture) { client in
                try await verifyRestart(client, service, replacement: replace)
            }
        }
    }

    func uncertainDesk(_ client: ChecklistClient, _ service: RoundService) async throws -> MediaLifecycleDesk {
        let desk = makeDesk(client)
        let uncertain = try await desk.read()
        XCTAssertTrue(uncertain.json.contains("check_receipt"), uncertain.json)
        XCTAssertFalse(uncertain.json.contains("resume_group"))
        let retained = try await client.pendingCommandIDs()
        XCTAssertEqual(retained, [service.reserved[0]])
        service.options.add(.absence)
        return desk
    }

    private func verifyRestart(_ client: ChecklistClient, _ service: RoundService, replacement: Bool) async throws {
        let desk = try await uncertainDesk(client, service)
        let proven = try await desk.propose("check_receipt")
        XCTAssertTrue(proven.json.contains(replacement ? service.replacement : service.groupID), proven.json)
        _ = try await desk.propose("resume_group")
        let cleared = try await client.pendingCommandIDs()
        XCTAssertTrue(cleared.isEmpty)
        XCTAssertEqual(service.posted.values, [service.reserved[0]])
    }

    func testSupersededApplyNeedsAbsenceOrItsActualReceiptAfterRestart() async throws {
        try await verifySuperseded(failed: false)
        try await verifySuperseded(failed: true)
    }

    private func verifySuperseded(failed: Bool) async throws {
        let service = RoundService()
        service.lookupAvailable.add(false)
        service.lose.add("media_bulk_apply")
        if failed { service.failed.add(0) } else { service.options.add(.missedApply) }
        let fixture = try service.fixture()
        try await fixture.withSession { _ in
            let desk = try await preparedDesk(fixture)
            _ = try await desk.propose("resume_group")
            desk.end()
            service.options.add(.superseded)
            if failed { service.options.add(.withReceipt) }
            service.lookupAvailable.add(true)
            service.options.add(.ambiguous)
            try await reopened(fixture) { client in
                try await inspectSuperseded(client, service, failed: failed)
            }
        }
    }

    private func inspectSuperseded(_ client: ChecklistClient, _ service: RoundService, failed: Bool) async throws {
        let desk = try await uncertainDesk(client, service)
        var result = try await desk.propose("check_receipt")
        if failed {
            let stillWaiting = try await client.pendingCommandIDs()
            XCTAssertEqual(stillWaiting, [service.reserved[0]])
            XCTAssertFalse(result.json.contains("resume_group"))
            service.options.add(.confirmedFailure)
            result = try await desk.propose("check_receipt")
            XCTAssertTrue(result.json.contains("Target Changed"), result.json)
        }
        XCTAssertTrue(result.json.contains("Superseded"), result.json)
        XCTAssertFalse(result.json.contains("resume_group"))
        XCTAssertFalse(result.json.contains("retry_failed"))
        _ = try await desk.propose("resume_group")
        let cleared = try await client.pendingCommandIDs()
        XCTAssertTrue(cleared.isEmpty)
        XCTAssertEqual(service.posted.values, [service.reserved[0]])
    }
}
