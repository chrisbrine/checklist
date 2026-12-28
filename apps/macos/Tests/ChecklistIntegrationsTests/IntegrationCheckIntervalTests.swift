@testable import ChecklistIntegrations
import Foundation
import XCTest

final class IntegrationCheckIntervalTests: XCTestCase {
    @MainActor
    func testCustomHoursSaveAndRefreshWithoutRounding() async {
        let store = IntegrationsStore(client: FakeIntegrationsClient())
        XCTAssertEqual(store.status.intervalHours, 48)
        for (input, expected) in [(" 0.1\n", 0.1), (".125", 0.125), ("1.23456789", 1.23456789), ("720", 720)] {
            store.showingCustomInterval = true
            store.customIntervalText = input
            await store.saveCustomInterval()
            XCTAssertNil(store.intervalError)
            XCTAssertFalse(store.showingCustomInterval)
            XCTAssertEqual(store.status.intervalHours, expected)
        }
        await store.updateInterval(hours: nil)
        XCTAssertNil(store.status.intervalHours)
        XCTAssertEqual(store.status.settingsRevision, 6)
    }

    @MainActor
    func testInvalidIntervalsStayEditableAndNeverSend() async {
        let client = FakeIntegrationsClient()
        client.saveSettingsHandler = { _ in
            XCTFail("Invalid interval sent")
            throw IntegrationsClientError.invalidResponse
        }
        let store = IntegrationsStore(client: client, announce: { _ in })
        store.showingCustomInterval = true
        for input in ["", "0", "-1", "0.0999", "720.001", "1.2.3", "1h", "NaN", "inf", "0x1p2"] {
            store.customIntervalText = input
            await store.saveCustomInterval()
            XCTAssertEqual(store.intervalError, IntegrationCheckInterval.rangeError)
            XCTAssertEqual(store.lastAnnouncement, store.intervalError)
            XCTAssertEqual(store.customIntervalText, input)
            XCTAssertTrue(store.showingCustomInterval)
        }
        await store.updateInterval(hours: .nan)
        XCTAssertEqual(store.intervalError, IntegrationCheckInterval.rangeError)
        XCTAssertEqual(store.status.intervalHours, 48)
    }

    func testLabelsAndEditableHours() {
        XCTAssertEqual(IntegrationCheckInterval.label(0.1), "6 minutes")
        XCTAssertEqual(IntegrationCheckInterval.label(0.25), "15 minutes")
        XCTAssertEqual(IntegrationCheckInterval.label(1), "1 hour")
        XCTAssertEqual(IntegrationCheckInterval.label(12), "12 hours")
        XCTAssertEqual(IntegrationCheckInterval.label(0.125), "\(IntegrationCheckInterval.text(0.125)) hours")
        XCTAssertEqual(IntegrationCheckInterval.text(48), "48")
        let locale = Locale(identifier: "fr_FR")
        XCTAssertEqual(IntegrationCheckInterval.text(1.125, locale: locale), "1,125")
        XCTAssertEqual(IntegrationCheckInterval.parse("1,125", locale: locale), 1.125)
    }

    func testStatusAndSettingsTransportForFractionalWholeAndOff() async throws {
        for (json, hours) in [("0.1", 0.1), ("1.125", 1.125), ("48", 48), ("null", nil)] as [(String, Double?)] {
            let client = IntegrationsHTTPClient(bridge: .init(
                read: { request in
                    XCTAssertEqual(request.path.last, "integration_status")
                    return Data(#"{"data":{"interval_hours":\#(json),"settings_revision":7}}"#.utf8)
                },
                stageCredential: { _ in Data() },
                command: { request in
                    XCTAssertEqual(request.method, "integration_settings_save")
                    let body = try XCTUnwrap(JSONSerialization.jsonObject(with: request.arguments) as? [String: Any])
                    XCTAssertEqual(body["expected_revision"] as? Int, 7)
                    let value = body["integration_check_interval_hours"]
                    if let hours { XCTAssertEqual(value as? Double, hours) }
                    else { XCTAssertTrue(value is NSNull) }
                    let saved = #"{"integration_check_interval_hours":\#(json),"settings_revision":8}"#
                    return IntegrationsCommandReply(commandID: "save", outcome: "succeeded", data: Data(saved.utf8))
                }
            ))
            let status = try await client.fetchStatus()
            XCTAssertEqual(status.intervalHours, hours)
            let saved = try await client.saveSettings(.init(intervalHours: hours, expectedRevision: status.settingsRevision))
            XCTAssertEqual(saved.intervalHours, hours)
            XCTAssertEqual(saved.settingsRevision, 8)
        }
    }
}
