@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
import ChecklistWorkspaceSummary
import Foundation
import XCTest

@MainActor
final class ProjectInfoReadTests: XCTestCase {
    private let project = PageProject(id: "p", name: "Project")
    private let digest = String(repeating: "a", count: 64)

    private func start(_ surface: ProjectInfoSurface, info: Bool) throws -> PageAddress {
        let path = "/v1/projects/\(project.selector)" + (info ? "?view=info" : "")
        let address = PageAddress(path, route: try NativeProjection.route(path, in: surface.routes))
        XCTAssertTrue(surface.accepts(address))
        return address
    }

    private func reply(_ revision: String = "4", icon: String = "art") throws -> PageValue {
        try PageValue(wire(["schema_version": 1, "item": ["id": project.id, "selector": project.selector,
            "revision": revision, "icon": ["object_id": icon, "version": "7", "sha256": digest]]]))
    }

    private func file() throws -> PageFile {
        let path = "checklist-app://localhost/v1/web/projects/\(project.selector)/icon/art?object_version=7&sha256=\(digest)"
        return try PageFile(AssetKey(XCTUnwrap(URL(string: path)), project: project))
    }

    func testStartupIconAndInfoReplyInEitherOrder() async throws {
        for detailFirst in [false, true] {
            let surface = ProjectInfoSurface(project: project, desk: InfoReadDesk())
            let bare = try start(surface, info: false), detail = try start(surface, info: true)
            for address in detailFirst ? [detail, bare] : [bare, detail] {
                let body = try reply(icon: address.query.isEmpty ? "other" : "art")
                XCTAssertNoThrow(try surface.delivered(body, for: address))
            }
            XCTAssertTrue(surface.lists(try file()))
            let refresh = try start(surface, info: false)
            XCTAssertTrue(surface.lists(try file()))
            XCTAssertThrowsError(try surface.delivered(reply("3"), for: refresh))
        }
    }

    func testStaleReadsCannotDisplaceEitherProjectReplyOrSurviveRevocation() async throws {
        for info in [true, false] {
            let surface = ProjectInfoSurface(project: project, desk: InfoReadDesk())
            let first = try start(surface, info: info), fresh = try start(surface, info: info)
            XCTAssertThrowsError(try surface.delivered(reply(), for: first))
            try surface.delivered(reply(), for: fresh)
            XCTAssertThrowsError(try surface.delivered(reply(), for: fresh))
            let pending = try start(surface, info: info)
            surface.changed()
            XCTAssertThrowsError(try surface.delivered(reply(), for: pending))
            let last = try start(surface, info: info)
            surface.scope(to: [])
            XCTAssertThrowsError(try surface.delivered(reply(), for: last))
            XCTAssertFalse(surface.lists(try file()))
        }
    }

    func testLegacyFallbackAndConcurrentIconLookupDuringSettingsValidation() async throws {
        let desk = InfoReadDesk(), surface = ProjectInfoSurface(project: project, desk: desk)
        _ = try start(surface, info: true) // A 400 from an older server has no delivered callback.
        try surface.delivered(reply(), for: start(surface, info: false))
        XCTAssertTrue(surface.lists(try file()))
        try surface.delivered(reply(), for: start(surface, info: true))
        let bare = try start(surface, info: false), icon = try reply(icon: "other")
        desk.duringValidation = { [weak surface] in
            do { try surface?.delivered(icon, for: bare) }
            catch { XCTFail("Heading reply was refused") }
        }
        let fields = ["sheet": "project_settings", "project_id": project.id]
        _ = try await surface.perform(PageRequest(kind: "native_sheet", fields: fields, view: UUID(), number: 1))
        XCTAssertEqual(desk.opened, PageID(project.id))
        XCTAssertTrue(surface.lists(try file()))
    }
}

@MainActor
private final class InfoReadDesk: ProjectInfoDesk {
    var duringValidation: () -> Void = {}
    var opened: PageID?
    func keep(_ projects: Set<PageID>) {}
    func reread() {}
    func openProject(_ project: PageID) {}
    func offer(_ title: String, action: @escaping @MainActor () -> Void) {}
    func validateSettings(project: PageID) async -> Bool { duringValidation(); return true }
    func openSettings(project: PageID) { opened = project }
}
