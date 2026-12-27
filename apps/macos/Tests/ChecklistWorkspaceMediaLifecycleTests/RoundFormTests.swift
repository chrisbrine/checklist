import ChecklistMedia
import ChecklistTransport
import XCTest
@testable import ChecklistWorkspaceMediaLifecycle

final class RoundFormTests: XCTestCase {
    func testCarryRequiresDisplayedAndIncludedDecisions() throws {
        let item = try MediaRow(.object(["id": .string("one"), "decision_id": .string("recorded"),
                                         "disposition": .string("accepted")]))
        let records = RoundRecords(header: .null, rows: [item], epics: [], closure: nil)
        var form = RoundForm()
        let shown = form.choices(records.rows, "items")
        let ref = try XCTUnwrap(shown.first?.ref)
        XCTAssertNotEqual(ref, item.id)
        var fields = ["mode": "items", "filter": "", "decision": "accepted", "section": "successor", "carry": ref]
        XCTAssertThrowsError(try form.accept(fields, records: records))
        fields["successors"] = ref
        try form.accept(fields, records: records)
        XCTAssertEqual(try form.selected("carry"), [item])
        fields["successors"] = "one"
        XCTAssertThrowsError(try form.accept(fields, records: records))
        fields["successors"] = ref + "," + ref
        XCTAssertThrowsError(try form.accept(fields, records: records))
    }

    func testOnlyListedPagesCanMove() throws {
        var form = RoundForm()
        let titles = Array(0..<49)
        XCTAssertEqual(form.slice(titles, "preview").count, 24)
        XCTAssertThrowsError(try form.move("receipts_next"))
        try form.move("preview_next")
        XCTAssertEqual(form.slice(titles, "preview").first, 24)
    }
}
