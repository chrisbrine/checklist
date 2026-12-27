import ChecklistTicketIntents
import ChecklistWorkPanels
import XCTest

/// Placeholder target handed over from T0 to T7 (`ChecklistWorkPanelsTests`).
@MainActor
final class WorkPanelsPlaceholderTests: XCTestCase {
    func testWorkProviderStubConformsToContract() {
        XCTAssertEqual(TicketFormKind.workForm.rawValue, "work_form")
    }
}
