import ChecklistNotePanels
import ChecklistTicketIntents
import XCTest

/// Placeholder target handed over from T0 to T4 (`ChecklistNotePanelsTests`).
@MainActor
final class NotePanelsPlaceholderTests: XCTestCase {
    func testNoteProviderStubConformsToContract() {
        XCTAssertEqual(TicketFormKind.note.rawValue, "note")
    }
}
