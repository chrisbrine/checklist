import ChecklistTestFixtures
import AppKit
import Foundation
import Observation
import SwiftUI
import XCTest
@testable import ChecklistApp
@testable import ChecklistMedia
import ChecklistStyle
@testable import ChecklistTransport

@MainActor
final class ProjectMediaPlacementTests: XCTestCase {
    func testMediaTabUsesOnlyEnabledTypesAndScopedETag() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == Self.navigationPath else { return false }
            Self.navigation(request, reply)
            return true
        }
        try await fixture.withSession { _ in
            let first = try await Self.configuration(fixture.client, project: "p")
            let cached = try await Self.configuration(fixture.client, project: "p")
            let quiet = try await Self.configuration(fixture.client, project: "q")
            XCTAssertTrue(first.isEnabled)
            XCTAssertTrue(cached.isEnabled)
            XCTAssertFalse(quiet.isEnabled)
            XCTAssertEqual(first.enabledTypes.map(\.id), ["animation"])
            XCTAssertEqual(cached.types.map(\.id), ["animation", "draft", "retired"])
            XCTAssertEqual(quiet.types.map(\.id), ["draft", "retired"])
            let calls = fixture.requests(Self.navigationPath)
            XCTAssertEqual(calls.map(\.query), ["project_id=p", "project_id=p", "project_id=q"])
            XCTAssertNil(calls.first?.headers["if-none-match"])
            XCTAssertEqual(calls.dropFirst().first?.headers["if-none-match"], Self.etag)
            XCTAssertNil(calls.last?.headers["if-none-match"])
        }
    }

    func testMediaTabDoesNotUseMismatchedRowsOrRefusedScope() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == Self.navigationPath else { return false }
            switch request.query {
            case "project_id=p":
                OwnerFixture.respond(reply, data: ["types": [Self.type("foreign", project: "q", state: "active")]])
            case "project_id=q":
                reply.json(403, ["error": ["code": "SCOPE_DENIED"]])
            default:
                reply.json(501, [:])
            }
            return true
        }
        try await fixture.withSession { _ in
            do {
                _ = try await Self.configuration(fixture.client, project: "p")
                XCTFail("The other project's type must not appear.")
            } catch ClientError.invalidResponse {}
            do {
                _ = try await Self.configuration(fixture.client, project: "q")
                XCTFail("The refused project must stay refused.")
            } catch ClientError.refused(403, _) {}
            let unsupported = try await Self.configuration(fixture.client, project: "unsupported")
            XCTAssertFalse(unsupported.isEnabled)
        }
    }

    func testSavedMediaSelectionRestoresOnlyInsideItsAuthorizedProject() throws {
        let watcher = WatchModel()
        watcher.selectProject(WatchID("p", "p"))
        let saved = WorkspaceWindowNavigation(destination: .tickets, watcher: watcher, mediaProject: "p".opaqueID)
        let encoded = try JSONEncoder().encode(saved)
        XCTAssertEqual(try JSONDecoder().decode(WorkspaceWindowNavigation.self, from: encoded), saved)
        var legacy = try XCTUnwrap(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
        legacy["destination"] = "media"
        legacy["mediaProject"] = nil
        let snapshot = try JSONDecoder().decode(WorkspaceWindowNavigation.self, from: JSONSerialization.data(withJSONObject: legacy))
        let visible = try XCTUnwrap(WatchRow(wire(["id": "p", "project_id": "p", "title": "Fixture"])))
        XCTAssertEqual(snapshot.restore(watcher, visibleProjects: [visible]), .tickets)
        XCTAssertEqual(snapshot.restoredMediaProject(watcher, visibleProjects: [visible]), "p".opaqueID)
        XCTAssertNil(snapshot.restoredMediaProject(watcher, visibleProjects: []))
        watcher.selectProject(WatchID("q", "q"))
        XCTAssertNil(snapshot.restoredMediaProject(watcher, visibleProjects: [visible]))
    }

    nonisolated private static let navigationPath = "/v1/queries/media_navigation"
    nonisolated private static let etag = "\"42-\(fixtureDigest)\""

    nonisolated private static func configuration(_ client: ChecklistClient, project: String) async throws -> ProjectMediaConfiguration {
        try await ProjectMediaConfiguration.read(project: project, client: client, namespace: "media-placement-test")
    }

    nonisolated private static func navigation(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) {
        if request.headers["if-none-match"] == etag {
            reply.send(304, headers: ["ETag": etag])
            return
        }
        let project = request.query == "project_id=p" ? "p" : "q"
        var types = [type("draft", project: project, state: "draft"), type("retired", project: project, state: "retired")]
        if project == "p" { types.insert(type("animation", project: project, state: "active"), at: 0) }
        reply.json(["data": ["types": types]], headers: ["ETag": etag])
    }

    nonisolated private static func type(_ id: String, project: String, state: String) -> [String: Any] {
        ["id": id, "title": id, "project_id": project, "state": state, "enabled": state == "active"]
    }
}
