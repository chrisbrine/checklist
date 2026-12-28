import AppKit
import SwiftUI
import XCTest
@testable import ChecklistOwner
@testable import ChecklistMedia
@testable import ChecklistStyle
@testable import ChecklistTransport

@MainActor
class MediaPageCase: XCTestCase {
    static var isActive = true
    let alone = MediaPageNetwork.Take()

    override func setUp() async throws {
        Self.isActive = true
        TakeSight.current = TakeSight(isSeen: { _ in true }, isActive: { _ in Self.isActive })
    }

    override func tearDown() async throws { TakeSight.current = TakeSight() }

    /// The note boxes from the top of the page down.
    func notes(_ view: HostedView) -> [NSTextField] { view.views(NSTextField.self).filter(\.isEditable) }

    func type(_ text: String, into field: NSTextField) {
        field.stringValue = text
        field.delegate?.controlTextDidChange?(Notification(name: NSControl.textDidChangeNotification, object: field))
    }

    /// What a group decision over the first two items would send, with the notes and the open decisions of this Mac.
    func group(notes: [OpaqueID: WatchValue] = [:], open: Set<OpaqueID> = []) throws -> MediaBulkPreview {
        let entries = (0..<2).map { ["item_id": "item-\($0)", "expected_revision": 3, "target_id": "target-\($0)", "review_basis_signature": fixtureDigest,
                                     "title": "Item \($0)", "disposition": "pending", "candidate_ids": ["candidate-\($0)"]] as [String: Any] }
        let client = try OwnerFixture { _, _, _ in false }.client
        let query = MediaBulkSelection(api: .init(client: client, project: "p"), round: "round", list: .null, explicit: nil, filter: .object([:]))
        return try MediaBulkPreview(snapshot: wire(["unpublished": 0, "entries": entries]), query: query,
                                    choice: .init(disposition: .accepted, note: "", undecidedOnly: true), drafts: notes, open: open)
    }
}

final class MediaPageTests: MediaPageCase {
    func testGroupPreviewPreservesOpenDecisionsAndOwnerNotes() throws {
        let noted = try group(notes: ["item-1".opaqueID: .object(["note": .string("Review this again")])])
        XCTAssertEqual(noted.items.map { $0["item_id"].string }, ["item-0"])
        XCTAssertEqual(noted.omissions[.unsentNote], 1)
        let open = try group(open: ["item-0".opaqueID])
        XCTAssertEqual(open.items.map { $0["item_id"].string }, ["item-1"])
        XCTAssertEqual(open.omissions[.openDecision], 1)
    }
}
