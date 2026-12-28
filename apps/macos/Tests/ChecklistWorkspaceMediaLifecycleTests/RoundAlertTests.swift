import AppKit
import ChecklistTransport
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceMediaLifecycle

extension MediaLifecycleTests {
    func testEndingAccessClosesTheVisibleNativeAlertAndClearsItsText() async throws {
        for long in [false, true] {
            let service = RoundService("closed")
            let fixture = try service.fixture()
            try await fixture.withSession { _ in
                let desk = makeDesk(fixture.client, place: .delete)
                desk.confirm = nil
                _ = try await desk.read()
                var fields = form
                fields["reason"] = String(repeating: "Private reason ", count: long ? 40 : 1)
                _ = try await desk.draft("edit_round", values: fields)
                let observed = Record<Bool>()
                let timer = dismissAlert(desk, observed: observed)
                defer { timer.invalidate() }
                do {
                    _ = try await desk.propose("delete_round")
                    XCTFail("An ended visit cannot confirm a change")
                } catch ClientError.revoked {}
                XCTAssertEqual(observed.values, [long])
                XCTAssertNil(desk.alert)
                XCTAssertTrue(service.sends.values.isEmpty)
            }
        }
    }

    private func dismissAlert(_ desk: MediaLifecycleDesk, observed: Record<Bool>) -> Timer {
        _ = NSApplication.shared
        let timer = Timer(timeInterval: 0.05, repeats: true) { _ in
            MainActor.assumeIsolated {
                guard let alert = desk.alert, NSApp.modalWindow === alert.window else { return }
                let text = (alert.accessoryView as? NSScrollView)?.documentView as? NSTextView
                observed.add(text != nil)
                XCTAssertTrue(alert.window.isVisible)
                XCTAssertTrue((text?.string ?? alert.informativeText).contains("Private reason"))
                desk.end()
                XCTAssertFalse(alert.window.isVisible)
                XCTAssertEqual(text?.string ?? alert.informativeText, "")
            }
        }
        RunLoop.main.add(timer, forMode: .modalPanel)
        return timer
    }
}
