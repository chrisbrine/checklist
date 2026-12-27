import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation
import XCTest
@testable import ChecklistWorkspaceStorageAdmin

final class StoragePageTests: XCTestCase {
    func testOnlyStorageUndoResumesInTheMatchingProject() throws {
        let entry = Data(#"{"action":"unarchive","project_id":"p","task_id":"t","undo":true}"#.utf8)
        func matches(_ arguments: Data, project: String, key: String) throws -> Bool {
            let target = DraftScope(projectID: project, form: "task_archive:" + key)
            return try StoragePending(id: "one", target: target, method: "task_archive", arguments: arguments, original: nil).matchesScope
        }
        XCTAssertTrue(try matches(entry, project: "p", key: "t"))
        XCTAssertFalse(try matches(entry, project: "q", key: "t"))
        XCTAssertFalse(try matches(entry, project: "p", key: "u"))
        let archive = Data(#"{"action":"archive","project_id":"p","task_id":"t"}"#.utf8)
        XCTAssertFalse(try matches(archive, project: "p", key: "t"))
    }

    func testSelectionsAreBoundedOpaqueAndFresh() throws {
        let items = (1...600).map { index -> (StorageRow, StorageChoice?) in
            (.init(title: "Ticket \(index)", detail: "Archived"), .ticket("private-id-\(index)"))
        }
        var page = StoragePage("Archive", .init(title: "Review"))
        page.list(.init(title: "Tickets", selection: "select_job"), items: items, page: 1)
        let json = try page.snapshot().json
        XCTAssertEqual(page.choices.count, StoragePage.limit)
        XCTAssertTrue(json.contains("next_page"))
        XCTAssertTrue(json.contains("previous_page"))
        XCTAssertFalse(json.contains("private-id"))
        let old = try XCTUnwrap(page.choices.keys.first)
        var new = StoragePage("Archive", .init(title: "Review"))
        new.list(.init(title: "Tickets", selection: "select_job"), items: items, page: 1)
        XCTAssertNil(new.choices[old])
    }
}
