import ChecklistTransport
import ChecklistWorkspacePages
import ChecklistWorkspacePeople
import Foundation
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures

struct ArchiveReader: PageReader {
    func read(_ address: PageAddress) async throws -> PageValue { throw PageRefusal() }
    func bytes(of file: PageFile) async throws -> PageFileHandle { throw PageRefusal() }
}

@MainActor
final class WorkspaceArchiveTests: XCTestCase {
    private let active = PageProject(id: "p", name: "Example", grantGeneration: "1")
    private let archive = PageProject(id: "old", name: "Example", archived: true, grantGeneration: "1")

    func testWorkspaceUsesActiveOverviewAndRetainsExplicitHistory() throws {
        let rows = try [workspaceRow(), workspaceRow(id: "old", archived: true)]
        XCTAssertEqual(WorkspacePageRegistry.projects(for: "overview", rows: rows), [active])
        XCTAssertEqual(WorkspacePageRegistry.projects(for: "agents", rows: rows), [active, archive])
        XCTAssertEqual(WorkspacePageRegistry.project(rows[1]), archive)
        let projects = WorkspacePageRegistry.projects(for: "activity", rows: rows)
        XCTAssertEqual(projects, [active, archive])
        let desk = WorkspaceDeskBridge(handlers: .init())
        for selected in [nil, "old", "p", "removed"] {
            let registry = WorkspacePageRegistry.activity(projects: projects, desk: desk, selected: selected)
            let make = try XCTUnwrap(registry.page("activity"))
            let surface = make(ArchiveReader())
            XCTAssertEqual(surface.start["surface"], "activity")
            XCTAssertEqual(surface.start["activity_project"], selected == "removed" ? nil : selected)
            XCTAssertEqual(surface.projects, [active, archive])
        }
    }

    func testArchivedActivityRequiresAnExplicitSelectionAndCurrentGrant() throws {
        let desk = WorkspaceDeskBridge(handlers: .init())
        let surface = ActivitySurface(projects: [active, archive], desk: desk)
        let all = "/v1/workspace/activity?limit=50"
        let history = "/v1/workspace/activity?project_id=\(archive.selector)&limit=50"
        let scoped = try PageAddress(history, route: NativeProjection.route(history, in: surface.routes))
        XCTAssertThrowsError(try deliverArchive(surface, path: all, scoped: false))
        try deliverArchive(surface, path: history, scoped: true)
        surface.scope(to: [active])
        XCTAssertFalse(surface.accepts(scoped))
        surface.scope(to: [active, PageProject(id: archive.id, name: archive.name)])
        try deliverArchive(surface, path: all, scoped: false)
        surface.scope(to: [active, archive])
        XCTAssertThrowsError(try deliverArchive(surface, path: all, scoped: false))
    }

    func testActivityRejectsLateSearchAndRefusesRawHistoryAfterAccessChanges() throws {
        let desk = WorkspaceDeskBridge(handlers: .init())
        let surface = ActivitySurface(projects: [active], desk: desk)
        let first = "/v1/workspace/activity?text=first&limit=50"
        let second = "/v1/workspace/activity?text=second&limit=50"
        let old = try PageAddress(first, route: NativeProjection.route(first, in: surface.routes))
        let current = try PageAddress(second, route: NativeProjection.route(second, in: surface.routes))
        let payload = try PageValue(wire([
            "schema_version": 1, "workspace_version": 1, "surface": "activity", "project_id": NSNull(),
            "rows": [String](), "total": "0", "has_more": false, "next_cursor": NSNull(), "previous_cursor": NSNull()
        ]))
        XCTAssertTrue(surface.accepts(old))
        XCTAssertTrue(surface.accepts(current))
        XCTAssertThrowsError(try surface.delivered(payload, for: old))
        try surface.delivered(payload, for: current)
        XCTAssertTrue(surface.accepts(old))
        surface.scope(to: [])
        XCTAssertThrowsError(try surface.delivered(payload, for: old))
        XCTAssertThrowsError(try NativeProjection.route("/v1/projects/\(active.selector)/history", in: surface.routes))
    }

    private func deliverArchive(_ surface: ActivitySurface, path: String, scoped: Bool) throws {
        let address = try PageAddress(path, route: NativeProjection.route(path, in: surface.routes))
        XCTAssertTrue(surface.accepts(address))
        let row: [String: Any] = ["id": "event", "kind": "task_completed", "project_id": archive.id,
                                  "created_at": "2026-12-26T17:15:00Z", "data": [String: String]()]
        var reply: [String: Any] = ["schema_version": 1, "workspace_version": 1, "surface": "activity",
                                    "rows": [row], "total": "1", "has_more": false,
                                    "next_cursor": NSNull(), "previous_cursor": NSNull(), "project_id": NSNull()]
        if scoped { reply["project_id"] = archive.id }
        try surface.delivered(PageValue(wire(reply)), for: address)
    }
}
