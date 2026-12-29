@testable import ChecklistSharedWeb
@testable import ChecklistWorkspaceSummary
import Foundation
import XCTest

@MainActor
final class CL1014SummaryETag304Tests: XCTestCase {
    private let alpha = PageProject(id: "alpha", name: "Alpha", grantGeneration: "7")
    private let shaA = String(repeating: "a", count: 64)

    func test304PreservesProjectInfoSurfaceIconAndSettingsAuthorization() async throws {
        let desk = SpySummaryDesk()
        let surface = ProjectInfoSurface(project: alpha, desk: desk)
        await surface.prepare()
        let icon = #"{"object_id":"icon-1","version":"2","sha256":"\#(shaA)"}"#
        let payload = """
        {"data":{"schema_version":1,"item":{"id":"alpha","selector":"\(alpha.selector)","name":"Alpha","revision":"5",
        "archived":false,"brief":"Guide","pinned_decisions":[],"icon":\(icon),"key_prefix":"AL","symbol":"folder",
        "origin":"Checklist","workspace_label":"Main","required_gates":["review"],"overrides":[],"cleanup":[]}}}
        """
        let source = PageSource(fetch: { _ in (Data(payload.utf8), "\"info-v5\"") }, load: { _, _ in throw PageRefusal() })
        let reads = DesktopReads(surface: surface, rules: PageRules(surface), scope: PageScope([alpha]), view: "v", source: source)
        let path = "/v1/projects/\(alpha.selector)?view=info"

        let first = try await reads.read(path, validator: "")
        let etag = try XCTUnwrap(first["etag"] as? String)
        let firstCount = await reads.projectCount
        XCTAssertEqual(firstCount, 1)

        surface.changed()
        let file = PageFile(try AssetKey(try XCTUnwrap(URL(string: "checklist-app://localhost/v1/web/projects/\(alpha.selector)/icon/icon-1?object_version=2&sha256=\(shaA)")), project: alpha))
        XCTAssertFalse(surface.lists(file))

        let hit = try await reads.read(path, validator: etag)
        XCTAssertEqual(hit["status"] as? Int, 304)
        let afterCount = await reads.projectCount
        XCTAssertEqual(afterCount, 1, "304 must skip JSON re-decode and re-projection")
        XCTAssertTrue(surface.lists(file), "304 must restore displayedIcon authorization")

        let req = PageRequest(kind: "native_sheet", fields: ["sheet": "project_settings", "project_id": "alpha"],
                              view: UUID(), number: 1)
        _ = try await surface.perform(req)
        XCTAssertEqual(desk.openedSettings, [PageID("alpha")])
    }

    func test304PreservesOverviewSurfaceGroupsAndSummary() async throws {
        let suite = "CL1014.Overview304." + UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let desk = SpySummaryDesk()
        let surface = OverviewSurface(projects: [alpha], desk: desk, defaults: defaults) { Date(timeIntervalSince1970: 1_798_300_000) }
        await surface.prepare()
        let view = UUID()
        let visit = try await surface.perform(PageRequest(kind: "begin_digest", fields: [:], view: view, number: 1))
        let since = try XCTUnwrap(visit["since"])

        let row = #"{"project_id":"alpha","id":"t1","key":"A-1","title":"Fix","revision":"3","status_id":"s1","category":"done","status_name":"Done","readiness":"ready"}"#
        let groupJSON = """
        {"data":{"schema_version":1,"workspace_version":1,"surface":"overview","groups":{
          "project_counts":{"rows":[{"id":"alpha","project_id":"alpha","ticket_count":"1"}],"total":"1","has_more":false},
          "needs_active":{"rows":[],"total":"0","has_more":false},
          "recent_reviews":{"rows":[],"total":"0","has_more":false},
          "completed_since":{"rows":[\(row)],"total":"1","has_more":false}
        }}}
        """
        let source = PageSource(fetch: { _ in (Data(groupJSON.utf8), "\"ov-1\"") }, load: { _, _ in throw PageRefusal() })
        let reads = DesktopReads(surface: surface, rules: PageRules(surface), scope: PageScope([alpha]), view: view.uuidString, source: source)
        let path = "/v1/workspace/overview?surface=overview&since=\(since)"

        let first = try await reads.read(path, validator: "")
        let etag = try XCTUnwrap(first["etag"] as? String)
        let firstCount = await reads.projectCount
        XCTAssertEqual(firstCount, 1)
        XCTAssertFalse(surface.groups.tickets.isEmpty)

        surface.changed()
        XCTAssertTrue(surface.groups.tickets.isEmpty)

        let hit = try await reads.read(path, validator: etag)
        XCTAssertEqual(hit["status"] as? Int, 304)
        let afterCount = await reads.projectCount
        XCTAssertEqual(afterCount, 1, "304 must skip re-decoding unchanged Overview payload")
        XCTAssertFalse(surface.groups.tickets.isEmpty, "304 must restore OverviewSurface delivered batch")
        _ = try await surface.perform(PageRequest(kind: "open_ticket", fields: ["project_id": "alpha", "task_id": "t1"],
                                                  view: view, number: 2))
        XCTAssertEqual(desk.openedTickets.count, 1)
    }
}
