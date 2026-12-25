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

    func testExactRoundTypeSchemaDrivesCardsAndComparison() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/queries/media_round_header" else { return false }
            let id = request.query?.contains("round_id=cards") == true ? "cards" : "standard"
            OwnerFixture.respond(reply, data: [
                "project_id": "p", "id": id, "state": "open",
                "type_revision": ["schema": Self.schema(loop: id == "cards")],
            ])
            return true
        }
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p")
            let animation = try await api.roundHeader("cards")
            let standard = try await api.roundHeader("standard")
            let cardSchema = try XCTUnwrap(animation?.value["type_revision"]["schema"])
            let standardSchema = try XCTUnwrap(standard?.value["type_revision"]["schema"])
            XCTAssertEqual(MediaRoundPresentation(schema: cardSchema), .cards)
            XCTAssertEqual(MediaRoundPresentation(schema: standardSchema), .comparison)
            let incomplete = try wire(Self.schema(loop: true, fields: ["character", "direction"]))
            XCTAssertEqual(MediaRoundPresentation(schema: incomplete), .comparison)
        }
    }

    /// CL-876: each review type of still pictures shows them, also one that a project made itself.
    func testEveryStartersTypeOpensWhereItsFilesShow() throws {
        let wanted: [MediaStarter: MediaRoundPresentation] = [
            .generic: .pictures, .animation: .pictures, .animationVideo: .cards, .story: .comparison, .video: .comparison, .audio: .comparison,
        ]
        for starter in MediaStarter.allCases {
            XCTAssertEqual(MediaRoundPresentation(schema: starter.schema(title: "Type")), wanted[starter], starter.rawValue)
        }
        let own = try wire(["layout": ["kind": "image_compare", "primary_slot_id": "front"], "slots": [["id": "front", "kind": "image"]]])
        XCTAssertEqual(MediaRoundPresentation(schema: own), .pictures)
        XCTAssertTrue(MediaRoundPresentation(schema: own).showsCards)
    }

    func testRoundPagesRequireExactProjectTypeStateAndOffset() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/queries/media_round_page" else { return false }
            Self.roundPage(request, reply)
            return true
        }
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p")
            let first = try await MediaRoundPage.read(api: api, type: "animation", state: .open, offset: 0)
            XCTAssertEqual(first.rows.map(\.id), ["open-0"])
            let next = try XCTUnwrap(first.next)
            let second = try await MediaRoundPage.read(api: api, type: "animation", state: .open, offset: next)
            XCTAssertEqual(second.rows.map(\.id), ["open-1"])
            XCTAssertNil(second.next)
            do {
                _ = try await MediaRoundPage.read(api: api, type: "animation", state: .archived, offset: 0)
                XCTFail("A stale open row must not appear in archived history.")
            } catch ClientError.invalidResponse {}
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

    nonisolated private static func schema(loop: Bool, fields: [String] = ["character", "animation_label", "direction"]) -> [String: Any] {
        ["layout": ["kind": "video_compare", "loop": loop], "fields": fields.map { ["id": $0] }]
    }

    nonisolated private static func roundPage(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) {
        let offset = request.query?.contains("offset=1") == true ? 1 : 0
        XCTAssertTrue(request.query?.contains("type_id=animation") == true)
        OwnerFixture.respond(reply, data: [
            "offset": offset, "has_more": offset == 0, "rows": [
                ["id": "open-\(offset)", "project_id": "p", "type_id": "animation", "state": "open"],
            ],
        ])
    }
}

extension ProjectMediaPlacementTests {
    func testRefreshReloadsOpenRoundItemsAndGroupCatalogueWithoutReplacingRoundView() async throws {
        let network = MediaRefreshNetwork()
        let fixture = try OwnerFixture { request, reply, _ in network.respond(request, reply) }
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p")
            let refresh = MediaRefreshTrigger()
            let window = try hostRound(api, trigger: refresh)
            defer { window.contentView = nil; window.close() }
            let initial = await XCTWaiter.fulfillment(of: [network.initial], timeout: 4)
            XCTAssertEqual(initial, .completed)
            refresh.id = UUID()
            let later = await XCTWaiter.fulfillment(of: [network.refreshed], timeout: 4)
            XCTAssertEqual(later, .completed)
            XCTAssertEqual(network.calls.values.filter { $0 == "header" }.count, 2)
            XCTAssertEqual(network.calls.values.filter { $0 == "items" }.count, 2)
            XCTAssertEqual(network.calls.values.filter { $0 == "groups" }.count, 2)
            XCTAssertEqual(refresh.appearances, 1)
        }
    }

    func testRetainedHistoryAllowsInspectionAndFencesRoundMutations() {
        let history = MediaRoundAccess(historyOnly: true)
        let actions: [MediaRoundSheet] = [.item, .link, .intake, .publication, .bulk, .cancel, .close,
                                          .archive, .send, .rework, .successor, .delete]
        XCTAssertFalse(history.allowsWrites)
        XCTAssertTrue(history.allows(.group))
        XCTAssertTrue(actions.allSatisfy { !history.allows($0) })
        XCTAssertTrue(actions.allSatisfy { MediaRoundAccess().allows($0) })
    }

    private func hostRound(_ api: MediaClient, trigger: MediaRefreshTrigger) throws -> NSWindow {
        _ = NSApplication.shared
        let bounds = NSRect(x: 0, y: 0, width: 900, height: 620)
        let window = NSWindow(contentRect: bounds, styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        let host = NSHostingView(rootView: MediaRefreshSurface(api: api, trigger: trigger))
        window.contentView = host
        host.frame = bounds
        host.layoutSubtreeIfNeeded()
        return window
    }
}

@MainActor @Observable
private final class MediaRefreshTrigger {
    var id = UUID()
    @ObservationIgnored var appearances = 0
}

private struct MediaRefreshSurface: View {
    let api: MediaClient
    let trigger: MediaRefreshTrigger

    var body: some View {
        MediaRoundWorkspace(api: api, roundID: "refresh-fixture", openTicket: { _ in }, changed: { _ in },
                            access: .init(refresh: trigger.id))
            .onAppear { trigger.appearances += 1 }
    }
}

private final class MediaRefreshNetwork: @unchecked Sendable {
    let initial = XCTestExpectation(description: "Original round header, items and groups")
    let refreshed = XCTestExpectation(description: "Refreshed round header, items and groups")
    let calls = Record<String>()

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        let count: Int
        switch request.path {
        case "/v1/queries/media_round_header":
            count = calls.add("header")
            OwnerFixture.respond(reply, data: header)
        case "/v1/queries/media_item_page":
            count = calls.add(request.query?.contains("limit=100") == true ? "groups" : "items")
            OwnerFixture.respond(reply, data: ["round_id": "refresh-fixture", "rows": [], "has_more": false])
        default: return false
        }
        if count == 3 { initial.fulfill() }
        if count == 6 { refreshed.fulfill() }
        return true
    }

    private var header: [String: Any] {
        ["project_id": "p", "id": "refresh-fixture", "state": "open", "type_id": "animation",
         "type_revision": ["schema": [
            "layout": ["kind": "video_compare", "loop": true],
            "fields": ["character", "animation_label", "direction"].map { ["id": $0] }
         ]]]
    }
}
