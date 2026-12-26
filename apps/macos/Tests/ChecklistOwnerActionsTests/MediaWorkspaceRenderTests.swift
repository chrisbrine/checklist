@testable import ChecklistTestFixtures
import AppKit
import ImageIO
import SwiftUI
import UniformTypeIdentifiers
import XCTest
@testable import ChecklistApp
@testable import ChecklistMedia
@testable import ChecklistOwner
import ChecklistStyle
@testable import ChecklistTransport

@MainActor
final class MediaWorkspaceRenderTests: XCTestCase {
    func testMediaLightAndDarkScreens() async throws {
        guard let destination = ProcessInfo.processInfo.environment["CHECKLIST_MEDIA_EVIDENCE"] else {
            throw XCTSkip("Set CHECKLIST_MEDIA_EVIDENCE to render Media.")
        }
        let folder = URL(fileURLWithPath: destination, isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let fixture = try OwnerFixture(route: Self.respond)
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p")
            let draft = try wire(Self.round(state: "draft"))
            let header = try wire(Self.round(state: "open"))
            let first = try MediaRow(wire(Self.summary("opening", title: "Opening shot", disposition: "pending")))
            let focused = MediaItemDetail(api: api, header: header, row: first, openTicket: { _ in }, changed: {})
            let configuration = try await ProjectMediaConfiguration.read(project: "p", client: fixture.client, namespace: "render",
                                                                         countingTakes: true)
            let scene = MediaWorkspace(project: "p", client: fixture.client, configuration: configuration, openTicket: { _ in })
            try await capture("media-browse", scene, folder: folder)
            try await capture("media-open", focused, folder: folder)
            let intake = MediaIntakeView(api: api, header: draft, initialIntakeID: "intake-one", changed: {})
            try await capture("media-intake", intake, folder: folder)
            try await capture("media-types", MediaTypeEditor(api: api, existing: nil) { _ in }, folder: folder)
            let round = MediaRoundCommandView(api: api, header: header, option: .close, committed: {})
            try await capture("media-round-actions", round, folder: folder)
            let fixturePage = try MediaPage(wire(Self.itemPage), round: "round")
            let group = MediaGroupReview(api: api, header: header, rows: fixturePage.rows, changed: {})
            try await capture("media-group", group, folder: folder)
            try await openRound(api, folder: folder)
            try await capture("media-blocked", try await blockedScene(fixture.client), folder: folder)
            XCTAssertFalse(fixture.requests("/v1/queries/media_navigation").isEmpty)
            XCTAssertFalse(fixture.requests("/v1/queries/media_item_get").isEmpty)
            XCTAssertFalse(fixture.requests("/v1/queries/media_item_page").isEmpty)
        }
    }

    private func openRound(_ api: MediaClient, folder: URL) async throws {
        let round = MediaRoundWorkspace(api: api, roundID: "round", openTicket: { _ in }, changed: { _ in })
        try await capture("media-item-list", round, folder: folder)
    }

    /// Every reason that the ticket names, beside its disabled button.
    private func blockedScene(_ client: ChecklistClient) async throws -> some View {
        let entry = try InboxEntry(wire(mediaEntry("opening", state: "open", target: "opening-target")))
        let review = try await MediaReview.read(client, entry: entry)
        let inspected = Set(review.evidence)
        func form(_ disposition: String, note: String = "", inspected: Set<MediaOriginal>) -> some View {
            MediaDecisionForm(review: review, inspected: inspected, disposition: .constant(disposition), note: .constant(note),
                              winner: .constant("")) { _ in }
        }
        let saved = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: "stranger")
        return VStack(alignment: .leading, spacing: Spacing.group) {
            form("needs_look", note: String(repeating: "Slower cast. ", count: 1_300), inspected: inspected).frame(maxHeight: 200)
            form("changes_requested", inspected: inspected)
            OwnerStepButton("Retry original decision", blocked: MediaDecisionStep.decision(review, inspected: [], choice: saved)) {}
            OwnerStepButton("Sign without a candidate",
                            blocked: MediaDecisionStep.decision(review, inspected: inspected, choice: saved), prominent: true) {}
        }.padding(Spacing.page)
    }

    private func capture<Content: View>(_ name: String, _ content: Content, folder: URL,
                                        title: String = "Sample Project") async throws {
        for mode in [ColorScheme.light, .dark] {
            let style = mode == .light ? "light" : "dark"
            let image = try await render(content, mode: mode, title: title)
            let url = folder.appendingPathComponent("restored-\(name)-\(style)-1280x800.png")
            let output = try XCTUnwrap(CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString,
                                                                      1, nil))
            CGImageDestinationAddImage(output, image, nil)
            XCTAssertTrue(CGImageDestinationFinalize(output))
        }
    }

    private func render<Content: View>(_ content: Content, mode: ColorScheme, title: String) async throws -> CGImage {
        let size = CGSize(width: 1280, height: 800)
        let view = HostedView(fixtureSurface(content, size: size, mode: mode, title: title), size: size, mode: mode)
        defer { view.close() }
        try await Task.sleep(for: .milliseconds(450))
        return try view.image()
    }

    private func fixtureSurface<Content: View>(_ content: Content, size: CGSize, mode: ColorScheme, title: String) -> some View {
        VStack(spacing: 0) {
            HStack {
                Label(title, systemImage: "folder")
                Spacer()
            }.padding(18)
            Divider()
            content.frame(maxWidth: .infinity, maxHeight: .infinity)
        }.background(.background).frame(width: size.width, height: size.height)
            .environment(\.colorScheme, mode)
    }

    nonisolated private static func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
                                           _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/queries/media_navigation":
            OwnerFixture.respond(reply, data: ["types": [
                type("image", "Image review"), type("editorial", "Editorial review")
            ]])
        case "/v1/workspace":
            OwnerFixture.respond(reply, data: ["owner_inbox": [
                "version": 1, "status": "open", "actionable_count": 2, "has_more": false, "next_cursor": NSNull(),
                "rows": ["opening", "title"].map { mediaEntry($0, state: "open", target: "\($0)-target") }
            ]])
        case "/v1/queries/media_type_get":
            OwnerFixture.respond(reply, data: type("editorial", "Editorial review"))
        case "/v1/queries/media_round_page":
            let state = request.query?.contains("state=open") == true ? "open" : "draft"
            OwnerFixture.respond(reply, data: ["rows": [round(state: state)], "offset": 0, "has_more": false])
        case "/v1/queries/media_round_header":
            OwnerFixture.respond(reply, data: round(state: "open"))
        case "/v1/queries/media_item_page":
            OwnerFixture.respond(reply, data: itemPage)
        case "/v1/queries/media_item_counts":
            OwnerFixture.respond(reply, data: ["round_id": "round", "counts": ["pending": 1]])
        case "/v1/queries/media_intake_get":
            OwnerFixture.respond(reply, data: intakePage)
        case "/v1/queries/media_item_get":
            OwnerFixture.respond(reply, data: item())
        default: return false
        }
        return true
    }

    nonisolated private static func type(_ id: String, _ name: String) -> [String: Any] {
        ["id": id, "project_id": "p", "title": name, "state": "active", "enabled": true, "revision": 1]
    }

    nonisolated private static func round(state: String) -> [String: Any] {
        ["id": "round", "project_id": "p", "title": "Scene review", "type_id": "editorial", "state": state,
         "revision": 1, "observed_context_token": "test-observation", "attention": [],
         "type_revision": ["schema": ["layout": ["kind": "text_compare"], "fields": []]],
         "manifest": ["id": "manifest", "digest": String(repeating: "f", count: 64)],
         "intakes": [["id": "intake-one", "state": "preview"]]]
    }

    nonisolated private static var intakePage: [String: Any] {
        ["id": "intake-one", "project_id": "p", "round_id": "round", "state": "preview", "revision": 1,
         "rows": [["id": "intake-row", "title": "Caption draft", "status": "valid", "disposition": "include",
                   "capture_state": "uncommitted", "slot_id": "text", "group_id": "Intro"]],
         "row_count": 1, "plan": ["id": "plan-fixture", "digest": String(repeating: "f", count: 64)]]
    }

    nonisolated private static var itemPage: [String: Any] {
        let rows = [summary("opening", title: "Opening shot", disposition: "pending"),
                    summary("title", title: "Title card", disposition: "needs_look"),
                    summary("walkthrough", title: "Walkthrough excerpt", disposition: "accepted")]
        return ["round_id": "round", "rows": rows, "has_more": false, "next_cursor": NSNull(),
                "counts": ["pending": 1, "accepted": 1, "needs_look": 1]]
    }

    nonisolated private static func summary(_ id: String, title: String, disposition: String) -> [String: Any] {
        let direction = id == "opening" ? "N" : id == "title" ? "NE" : "E"
        return ["id": id, "title": title, "revision": 1, "target_id": "\(id)-target", "disposition": disposition,
                "metadata": ["direction": direction]]
    }

    nonisolated private static func item() -> [String: Any] {
        let text = "The prototype opens on the new title card before showing the guide."
        let encoded = Data(text.utf8)
        let basis = String(repeating: "a", count: 64)
        let target: [String: Any] = [
            "id": "opening-target", "title": "Opening shot", "review_basis_signature": basis, "revision": 1,
            "manifest_id": "manifest", "candidate_ids": ["take"], "attachment_reference_ids": []
        ]
        let inline: [String: Any] = [
            "kind": "inline", "target_id": "opening-target", "target_revision": 1,
            "candidate_id": "take", "slot_id": "text", "sha256": encoded.ownerDigest, "size": encoded.count
        ]
        return ["id": "opening", "project_id": "p", "round_id": "round", "revision": 1, "target": target,
                "published": true, "originals": [], "inline_evidence": [inline],
                "candidates": [["id": "take", "slots": [["slot_id": "text", "text": text]]]],
                "owner_dispositions": ["accepted", "changes_requested", "needs_look", "excluded"]]
    }
}

extension MediaWorkspaceRenderTests {
    func testProjectMediaTabsRenderConfiguredAndUnconfiguredProjects() async throws {
        guard let destination = ProcessInfo.processInfo.environment["CHECKLIST_MEDIA_EVIDENCE"] else {
            throw XCTSkip("Set CHECKLIST_MEDIA_EVIDENCE to render project Media tabs.")
        }
        let folder = URL(fileURLWithPath: destination, isDirectory: true)
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == "/v1/queries/media_navigation", request.query == "project_id=q" {
                OwnerFixture.respond(reply, data: ["types": []])
                return true
            }
            return Self.respond(request, reply, service)
        }
        try await fixture.withSession { _ in
            try await projectTabScene(fixture.client, project: "p", expected: true, folder: folder)
            try await projectTabScene(fixture.client, project: "q", expected: false, folder: folder)
        }
    }

    private func projectTabScene(_ client: ChecklistClient, project: String, expected: Bool, folder: URL) async throws {
        let read = try await ProjectMediaConfiguration.read(project: project, client: client, namespace: "project-tab-render",
                                                            countingTakes: true)
        XCTAssertEqual(read.isEnabled, expected)
        let scene = VStack(spacing: 0) {
            ProjectWorkspaceTabs(selected: .tickets, mediaSelected: read.isEnabled, allowsMedia: read.isEnabled,
                                 waiting: read.waiting, chooseTab: { _ in }, chooseMedia: {})
            if read.isEnabled {
                MediaWorkspace(project: project, client: client, configuration: read, openTicket: { _ in })
            } else {
                ContentUnavailableView("No tickets", systemImage: "checklist")
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        let name = expected ? "project-media-configured" : "project-media-unconfigured"
        try await capture(name, scene, folder: folder, title: expected ? "Storybook Studio" : "Northstar Tools")
    }

    func testDirectionGroupControlsRender() async throws {
        guard let destination = ProcessInfo.processInfo.environment["CHECKLIST_MEDIA_EVIDENCE"] else {
            throw XCTSkip("Set CHECKLIST_MEDIA_EVIDENCE to render the direction controls.")
        }
        let folder = URL(fileURLWithPath: destination, isDirectory: true)
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/queries/media_item_page" else { return false }
            OwnerFixture.respond(reply, data: Self.directionPage)
            return true
        }
        try await fixture.withSession { _ in
            var header = Self.round(state: "open")
            header["type_revision"] = ["schema": ["fields": [
                ["id": "character"], ["id": "animation_label"], ["id": "direction"],
            ]]]
            let page = try MediaPage(wire(Self.directionPage), round: "round")
            let api = MediaClient(client: fixture.client, project: "p")
            let group = MediaGroupReview(api: api, header: try wire(header), rows: page.rows, changed: {})
            try await capture("media-group", group, folder: folder)
            XCTAssertFalse(fixture.requests("/v1/queries/media_item_page").isEmpty)
        }
    }

    nonisolated private static var directionPage: [String: Any] {
        let directions = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"]
        let rows = (0..<10).map { index -> [String: Any] in
            var row = summary("frame-\(index)", title: "Walk take \(index + 1)", disposition: "pending")
            row["metadata"] = ["character": index < 8 ? "Runner" : "Pilot", "animation_label": "Walk",
                               "direction": directions[index % directions.count]]
            return row
        }
        return ["round_id": "round", "rows": rows, "next_cursor": "direction-page-2", "has_more": true,
                "counts": ["pending": 12]]
    }
}
