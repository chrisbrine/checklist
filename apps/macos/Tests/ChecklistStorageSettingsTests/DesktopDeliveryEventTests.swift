import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistPreferences
@testable import ChecklistTransport

final class DesktopDeliveryEventTests: XCTestCase, @unchecked Sendable {
    func testLiveApplicationStreamCarriesExactIssueAndResolutionAddress() async throws {
        let first = try Self.fields(state: "uncertain")
        let clear = try Self.fields(state: "clear", event: "other")
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/events" else { return false }
            reply.stream()
            reply.write(ActivityFrame.ready("ready"))
            reply.write(Self.frame(first, cursor: "issue"))
            reply.write(Self.frame(clear, cursor: "clear"))
            reply.write(ActivityFrame.checkpoint("after"))
            return true
        }
        defer { fixture.server.close() }
        _ = try await fixture.client.probe()
        fixture.device.permit()
        try await fixture.client.pair(approvalID: fixture.service.approval, code: fixture.service.code,
                                      confirmedServerID: fixture.service.serverID)
        let received = Record<ResourceInvalidation>()
        let finish = expectation(description: "Both live delivery events arrived")
        let run = Task {
            try await fixture.client.watch(apply: { _, changes, _ in
                Self.record(changes, in: received, finish: finish)
            }, status: { _ in })
        }
        await fulfillment(of: [finish], timeout: 5)
        run.cancel()
        _ = await run.result
        await fixture.client.close()
        let events = received.values
        XCTAssertEqual(events.map { $0.delivery?.issue_state }, ["uncertain", "clear"])
        var ledger = DesktopDeliveryLedger()
        ledger.apply(Array(events.prefix(1)))
        let signal = try XCTUnwrap(ledger.signals.first)
        XCTAssertEqual(signal.target, .delivery(try Self.address()))
        let route = AlertNotificationRoute(installation: "store", signal: signal)
        XCTAssertEqual(route.authorizedTarget(installation: "store", eligible: ledger.signals), signal.target)
        ledger.apply(Array(events.dropFirst()))
        XCTAssertTrue(ledger.signals.isEmpty)
        XCTAssertNil(route.authorizedTarget(installation: "store", eligible: ledger.signals))
    }

    private static func record(_ changes: [ResourceInvalidation], in received: Record<ResourceInvalidation>,
                               finish: XCTestExpectation) {
        for change in changes where change.delivery != nil {
            if received.add(change) == 2 { finish.fulfill() }
        }
    }

    @MainActor
    func testGenerationScopedClearDismissesOnlyPriorAlertAndCannotReviveIt() throws {
        var ledger = DesktopDeliveryLedger()
        let baseline = try Self.event(state: "clear", generation: "8")
        ledger.apply([baseline])
        let preferences = DesktopAlertPreferences(defaults: EphemeralPreferences())
        preferences.enabled = true
        preferences.mode = .all
        var planner = DesktopAlertPlanner()
        XCTAssertTrue(planner.update(ledger.signals, preferences: preferences, installation: "s", authorized: true).send.isEmpty)

        let old = try Self.event(state: "failed")
        let new = try Self.event(state: "held_for_approval", generation: "8")
        ledger.apply([old, new])
        let first = planner.update(ledger.signals, preferences: preferences, installation: "s", authorized: true)
        XCTAssertEqual(first.send.count, 2)
        first.send.forEach { planner.didSend($0) }
        let original = StorageLink.delivery(try Self.address())
        let prior = try XCTUnwrap(first.send.first { $0.target == original })
        let forged = try Self.event(state: "clear", outerProject: "foreign")
        ledger.apply([forged, try Self.event(state: "clear", generation: "09"), try Self.event(state: "clear")])
        XCTAssertEqual(ledger.signals.map(\.target), [.delivery(try Self.address(generation: "8"))])
        let resolution = planner.update(ledger.signals, preferences: preferences, installation: "s", authorized: true)
        XCTAssertEqual(resolution.remove, [DesktopAlertPlanner.Key(prior)])
        let route = AlertNotificationRoute(installation: "scope", signal: prior)
        XCTAssertNil(route.authorizedTarget(installation: "scope", eligible: ledger.signals))

        let note = StorageLink.note(project: "p", ticket: "t", id: "n")
        ledger.replace(note, legacy: [prior])
        ledger.revoke(project: "p".opaqueID)
        ledger.replace(note, legacy: [prior])
        XCTAssertTrue(ledger.signals.isEmpty)
    }

    private static func frame(_ body: Data, cursor: String) -> String {
        "event: change\nid: \(cursor)\ndata: \(String(decoding: body, as: UTF8.self))\n\n"
    }

    private static func fields(state: String, generation: String = "7", outerProject: String = "p",
                               event: String = "delivery-event") throws -> Data {
        try JSONSerialization.data(withJSONObject: [
            "event_id": event, "project_id": outerProject, "entity_kind": "delivery", "entity_id": "d",
            "kind": "delivery", "delivery": [
                "project_id": "p", "task_id": "t", "message_id": "n", "delivery_id": "d",
                "recipient_authorization_generation": generation, "issue_state": state,
            ],
        ])
    }

    private static func event(state: String, generation: String = "7", outerProject: String = "p") throws -> ResourceInvalidation {
        try JSONDecoder().decode(ResourceInvalidation.self, from: fields(state: state, generation: generation, outerProject: outerProject))
    }

    private static func address(generation: String = "7") throws -> DeliveryAlertAddress {
        try XCTUnwrap(DeliveryAlertAddress(project: "p".opaqueID, ticket: "t".opaqueID, message: "n".opaqueID,
                                         delivery: "d".opaqueID, generation: generation.opaqueID))
    }
}
