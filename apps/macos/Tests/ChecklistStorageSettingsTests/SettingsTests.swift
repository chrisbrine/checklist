import ChecklistTestFixtures
import ChecklistOwner
@testable import ChecklistPreferences
import XCTest

final class SettingsTests: XCTestCase {
    func testDiagnosticsSerializesOnlyAllowedFieldsAndTypes() throws {
        let source = try wire(["schema_version": 1, "record_counts": ["project": 2, "/private/location": 4, "task": "private"],
                               "service": ["version": "unexpected-private-value", "build_number": 3, "token": "redact"],
                               "owner": ["name": "private"]])
        let result = RedactedDiagnostics.make(source)
        XCTAssertEqual(result["record_counts"].fields, ["project": .integer(2)])
        XCTAssertEqual(result["service"].fields, ["build_number": .integer(3)])
        XCTAssertNil(result["owner"].string)
    }

    @MainActor
    func testAlertsSkipStartupUseScopedModesAndRemoveResolvedNotifications() {
        let preferences = DesktopAlertPreferences(defaults: EphemeralPreferences())
        preferences.enabled = true
        preferences.mode = .all
        preferences.setProject("b", installation: "one", mode: .quiet)
        XCTAssertEqual(preferences.projectMode("b", installation: "two"), .inherit)
        var planner = DesktopAlertPlanner()
        let old = signal("old", project: "a")
        let fresh = signal("new", project: "a")
        let quiet = signal("new", project: "b")
        XCTAssertTrue(planner.update([old], preferences: preferences, installation: "one", authorized: true).send.isEmpty)
        XCTAssertEqual(planner.update([old, fresh, quiet], preferences: preferences, installation: "one", authorized: true).send, [fresh])
        planner.didSend(fresh)
        XCTAssertEqual(planner.update([old, quiet], preferences: preferences, installation: "one", authorized: true).remove,
                       [DesktopAlertPlanner.Key(fresh)])
    }

    func testAlertLinksUseTheExactScopedRequestAndTicket() throws {
        let row = try wire(["id": "request", "kind": "request", "project_id": "p", "task_id": "t", "status": "open"])
        XCTAssertEqual(AlertProjection.request(row)?.target, .needsYou(project: "p", request: "request", review: nil))
        let review = try wire(["id": "review", "kind": "review", "request_id": "request", "project_id": "p", "task_id": "t", "status": "open"])
        XCTAssertEqual(AlertProjection.request(review)?.target, .needsYou(project: "p", request: "request", review: "review"))
        XCTAssertNil(try AlertProjection.request(wire(["id": "request", "project_id": "p", "status": "snoozed"])))
        let ticket = try wire(["id": "t", "project_id": "p", "status_category": "done"])
        XCTAssertNil(AlertProjection.ticket(ticket))
    }

    func testDeliveredNotificationRouteSurvivesRestartAndRequiresCurrentAuthority() throws {
        let alert = signal("same-id", project: "p")
        let route = AlertNotificationRoute(installation: "server:original", signal: alert)
        let wire = try JSONEncoder().encode(route)
        let restarted = try XCTUnwrap(AlertNotificationRoute.decode(wire, identifier: route.identifier))
        XCTAssertEqual(restarted.authorizedTarget(installation: "server:original", eligible: [alert]), alert.target)
        XCTAssertNil(restarted.authorizedTarget(installation: "server:replacement", eligible: [alert]))
        XCTAssertNil(restarted.authorizedTarget(installation: "server:original", eligible: []))
        XCTAssertNil(restarted.authorizedTarget(installation: "server:original", eligible: [signal("same-id", project: "q")]))
        XCTAssertNil(AlertNotificationRoute.decode(wire, identifier: "checklist.wrong"))
    }

    /// The request is answered or canceled when the owner presses, so no list has it any more.
    func testAnAlertStillOpensItsRequestAndAnOlderLinkIsReadAsTheRecordOfNow() throws {
        func route(_ id: String, _ target: StorageLink, _ kind: DesktopAlertSignal.Kind = .needsYou) throws -> AlertNotificationRoute {
            let made = AlertNotificationRoute(installation: "one", signal: .init(id: id, project: "p", revision: "1", kind: kind, target: target))
            return try XCTUnwrap(AlertNotificationRoute.decode(JSONEncoder().encode(made), identifier: made.identifier))
        }
        let exact = StorageLink.needsYou(project: "p", request: "ask", review: "review")
        let now = DesktopAlertSignal(id: "review:review", project: "p", revision: "2", kind: .needsYou, target: exact)
        let older = StorageLink.ownerInbox(project: "p", kind: "review", id: "review")
        XCTAssertEqual(try route("review:review", exact).clicked(installation: "one", eligible: []), exact)
        XCTAssertEqual(try route("review:review", older).clicked(installation: "one", eligible: [now]), exact)
        XCTAssertEqual(try route("review:review", older).clicked(installation: "one", eligible: []), older)
        XCTAssertNil(try route("review:review", exact).clicked(installation: "two", eligible: [now]))
        for other in [StorageLink.ticket(project: "p", id: "t"), .ownerInbox(project: "p", kind: "media", id: "take")] {
            XCTAssertNil(try route("x", other).clicked(installation: "one", eligible: []), "\(other) is not current")
        }
        let text = #"{"request":{"project":"p","id":"ask"}}"#
        XCTAssertEqual(try JSONDecoder().decode(StorageLink.self, from: Data(text.utf8)), .request(project: "p", id: "ask"))
    }

    func testDeliveryAlertsRequireTheExactNoteAndAnUnacknowledgedFailure() throws {
        let note = StorageLink.note(project: "p", ticket: "t", id: "n")
        let data = try wire(["task_id": "t", "message_id": "n", "deliveries": [
            ["project_id": "p", "id": "failed", "message_id": "n", "recipient_authorization_generation": "3",
             "route_receipt": ["result": "failed"]],
            ["project_id": "q", "id": "foreign", "message_id": "n", "recipient_authorization_generation": "3",
             "push_state": "unavailable"],
            ["project_id": "p", "id": "addressed", "message_id": "n", "recipient_authorization_generation": "3",
             "state": "acknowledged", "push_state": "unavailable"]
        ]])
        let issues = AlertProjection.deliveryIssues(data, target: note)
        let address = try XCTUnwrap(DeliveryAlertAddress(project: "p".opaqueID, ticket: "t".opaqueID,
                                                       message: "n".opaqueID, delivery: "failed".opaqueID, generation: "3".opaqueID))
        XCTAssertEqual(issues.map(\.target), [.delivery(address)])
        XCTAssertEqual(issues.first?.kind, .deliveryIssue)
        XCTAssertTrue(AlertProjection.deliveryIssues(data, target: .note(project: "p", ticket: "t", id: "other")).isEmpty)
    }

    private func signal(_ id: String, project: String) -> DesktopAlertSignal {
        .init(id: id, project: project, revision: "1", kind: .needsYou, target: .request(project: project, id: id))
    }
}

final class EphemeralPreferences: UserDefaults {
    private let lock = NSLock()
    private var values: [String: Any] = [:]

    init() { super.init(suiteName: nil)! }

    override func object(forKey key: String) -> Any? { lock.withLock { values[key] } }
    override func bool(forKey key: String) -> Bool { object(forKey: key) as? Bool ?? false }
    override func string(forKey key: String) -> String? { object(forKey: key) as? String }
    override func dictionary(forKey key: String) -> [String: Any]? { object(forKey: key) as? [String: Any] }
    override func set(_ value: Any?, forKey key: String) { lock.withLock { values[key] = value } }
    override func set(_ value: Bool, forKey key: String) { set(value as Any, forKey: key) }
}
