@testable import ChecklistSharedWeb
import Foundation
import XCTest

final class WorkspaceFileTests: XCTestCase {
    func testOnlyIconsExposeTheirObjectID() throws {
        let project = PageProject(id: "alpha", name: "Alpha")
        let digest = String(repeating: "a", count: 64)
        func file(_ route: String) throws -> PageFile {
            let base = "checklist-app://localhost/v1/web/projects/\(project.selector)/"
            let url = try XCTUnwrap(URL(string: base + route + "?object_version=7&sha256=" + digest))
            return try PageFile(AssetKey(url, project: project))
        }
        XCTAssertEqual(try file("icon/object").iconID, PageID("object"))
        XCTAssertNotEqual(try file("icon/other").iconID, PageID("object"))
        XCTAssertNil(try file("media/r/i/t/object").iconID)
        XCTAssertNil(try file("tickets/t/attachments/object/original").iconID)
    }

    func testCopiedAddressRetainsIdentityButRepeatedURLStartsANewRead() {
        let first = PageAddress("/v1/workspace/overview?surface=overview")
        let delivered = first
        XCTAssertEqual(first.readID, delivered.readID)
        XCTAssertNotEqual(first.readID, PageAddress(first.text).readID)
    }
}
