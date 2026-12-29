import AppKit
import AVFoundation
import ChecklistStyle
import ChecklistTestViews
import SwiftUI
import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
@testable import ChecklistTrustedControls

@MainActor
final class AnswerInspectionTests: XCTestCase {
    private struct File: Sendable {
        let id: String
        let name: String
        let version: Int
        let data: Data

        var record: [String: Any] {
            ["project_id": "p", "task_id": "t", "attachment_id": id, "attachment_revision": 5, "name": name,
             "object_version": version, "mode": "managed", "availability": "available", "size": data.count, "sha256": data.ownerDigest]
        }

        var metadata: [String: Any] {
            record.merging(["id": id, "revision": 5, "unlinked": false]) { old, _ in old }
        }

        func lease(_ origin: String) -> [String: Any] {
            let clock = ISO8601DateFormatter()
            let token = UUID().uuidString.lowercased()
            let grant: [String: Any] = ["url": "\(origin)/checklist-managed/projects/p/\(id)?shape=fixture",
                                       "headers": ["x-checklist-grant": token],
                                       "expires_at": clock.string(from: Date().addingTimeInterval(120))]
            return metadata.merging([
                "representation": "original", "object_id": UUID().uuidString, "transfer": grant,
                "read_hold_id": UUID().uuidString, "read_hold_expires_at": clock.string(from: Date().addingTimeInterval(240)),
                "offset": 0, "length": data.count, "next_offset": data.count, "eof": true, "chunk_sha256": data.ownerDigest,
            ]) { old, _ in old }
        }
    }

    private nonisolated static func serve(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
                                          _ service: ScriptedService, _ files: [File]) -> Bool {
        let current = files[0]
        switch request.path {
        case "/v1/projects/p/requests/request-1":
            var row = requestRow()
            row["target_attachment_id"] = current.id
            row["target_sha256"] = current.data.ownerDigest
            row["questions"] = [["id": "q", "type": "approval", "prompt": "Approve this file?"]]
            row["file_requests"] = []
            OwnerFixture.respond(reply, data: ["request": row])
        case "/v1/projects/p/review-requests/review-1/context":
            var context = reviewContext()
            context["inspection_targets"] = [current.record]
            context["previous_inspection_targets"] = files.dropFirst().map(\.record)
            OwnerFixture.respond(reply, data: context)
        case "/v1/queries/attachment_read":
            OwnerFixture.respond(reply, data: current.metadata)
        case "/v1/commands/attachment_read":
            guard let id = request.fields["attachment_id"] as? String, let file = files.first(where: { $0.id == id }) else { return false }
            reply.json(OwnerFixture.receipt(request.headers["checklist-command-id"] ?? "", data: file.lease(service.origin.description)))
        case "/v1/commands/attachment_read_release":
            let hold = request.fields["read_hold_id"] as? String ?? ""
            reply.json(OwnerFixture.receipt(request.headers["checklist-command-id"] ?? "", data: ["read_hold_id": hold]))
        default:
            guard let file = files.first(where: { request.path == "/checklist-managed/projects/p/" + $0.id }) else { return false }
            reply.send(200, bytes: file.data, headers: ["Cache-Control": "no-store"])
        }
        return true
    }

    private func page(_ files: [File], scale: CGFloat, mode: ColorScheme = .light,
                      first: @escaping OwnerFixture.Route = { _, _, _ in false },
                      _ work: (HostedView, RequestDesk) async throws -> Void) async throws {
        let fixture = try OwnerFixture { first($0, $1, $2) || Self.serve($0, $1, $2, files) }
        try await fixture.withSession { _ in
            fixture.device.permit(40)
            let entry = try reviewEntry()
            let desk = RequestDesk.of(fixture.client, RequestTarget(entry))
            try await desk.open()
            let view = AnswerStrip(session: AnswerSession(desk: desk))
                .background(Color(nsColor: .windowBackgroundColor))
                .environment(\.checklistTextScale, scale).environment(\.colorScheme, mode)
            let host = HostedView(view, size: CGSize(width: 900, height: 598), mode: mode)
            defer { host.close() }
            try await host.wait("the requested and retained originals") { desk.fresh && desk.evidence.count == files.count }
            try await work(host, desk)
            XCTAssertTrue(fixture.requests("/v1/commands/human_request_answer").isEmpty)
        }
    }

    private func show(_ host: HostedView, _ desk: RequestDesk, _ indices: [Int], text: Bool = false) async throws {
        desk.look(at: indices)
        try await host.wait("all original files") {
            if text { return self.textDocument(host) != nil }
            return host.views(InspectionDrawing.Picture.self).count == indices.count
        }
        try await Task.sleep(for: .milliseconds(160))
        _ = try host.image()
        XCTAssertFalse(host.shows("This file could not be shown"))
    }

    private func textDocument(_ host: HostedView) -> NSView? {
        host.views(NSScrollView.self).compactMap(\.documentView).first { $0.bounds.height > 4_000 }
    }

    private func capture(_ host: HostedView, _ name: String, scale: CGFloat) throws {
        let controls = host.views(DecisionButton.self)
        let surface = try XCTUnwrap(controls.first { $0.key == "title" }?.gate?.surface)
        let close = controls.first { $0.title == "Close viewer" }
        XCTAssertEqual(close?.textScale, scale, name)
        XCTAssertEqual(close?.hit, true, name)
        if let close {
            let gap = host.place(surface).minY - host.place(close).maxY
            XCTAssertGreaterThanOrEqual(gap, 6, name)
            print("VIEWER \(name) closeGap=\(gap) height=\(host.place(close).height)")
        }
        guard let folder = ProcessInfo.processInfo.environment["CHECKLIST_STRIP_EVIDENCE"] else { return }
        let png = try NSBitmapImageRep(cgImage: host.image()).representation(using: .png, properties: [:])
        try XCTUnwrap(png).write(to: URL(fileURLWithPath: folder).appending(path: name + ".png"))
    }

    private func movies() async throws -> [File] {
        let current = try await PageClip.movie(1)
        let prior = try await PageClip.movie(2)
        return [File(id: "current", name: "walk.mp4", version: 3, data: current),
                File(id: "previous", name: "walk.mp4", version: 2, data: prior)]
    }

    private func verifyVideo(_ host: HostedView, _ name: String, count: Int = 1, scale: CGFloat = 1) throws {
        let controls = host.views(DecisionButton.self)
        for title in ["Play", "Pause", "Restart"] {
            let buttons = controls.filter { $0.title == title }
            XCTAssertEqual(buttons.count, count, "\(name) \(title)")
            XCTAssertEqual(Set(buttons.map(\.key)).count, count)
            XCTAssertTrue(buttons.allSatisfy { $0.hit && $0.isEnabled && $0.textScale == scale }, name)
        }
        let players = host.views(InspectionDrawing.Picture.self).compactMap(\.content?.player)
        XCTAssertEqual(players.count, count)
        try capture(host, name, scale: scale)
    }

    func testVideoBeforeAndAfterCreditAndOnReopening() async throws {
        try await page(movies(), scale: 1) { host, desk in
            try await self.show(host, desk, [0])
            XCTAssertTrue(desk.inspected.isEmpty)
            try self.verifyVideo(host, "movie-first")
            // Offscreen windows never earn a look. Project the state after a successful witness.
            desk.inspected.insert(desk.evidence[0])
            try await host.wait("the credited file") { host.shows("Looked at") }
            try self.verifyVideo(host, "movie-looked")
            desk.viewing = nil
            try await host.wait("the viewer to close") { host.views(InspectionDrawing.Picture.self).isEmpty }
            try await self.show(host, desk, [0])
            try self.verifyVideo(host, "movie-reopened")
        }
    }

    func testEarlierVideoAndBothComparisonPanesKeepTheirControls() async throws {
        try await page(movies(), scale: 1.8, mode: .dark) { host, desk in
            try await self.show(host, desk, [1])
            try self.verifyVideo(host, "movie-earlier", scale: 1.8)
            desk.viewing = nil
            try await host.wait("the earlier movie to close") { host.views(InspectionDrawing.Picture.self).isEmpty }
            try await self.show(host, desk, [0, 1])
            try self.verifyVideo(host, "movie-compare", count: 2, scale: 1.8)
            XCTAssertTrue(desk.inspected.isEmpty)
        }
    }

    func testOriginalAndTwoPictureComparisonFitAboveTheStrip() async throws {
        let current = try PageClip.sheet(width: 640, height: 360)
        let prior = try PageClip.sheet(width: 360, height: 640)
        let files = [File(id: "current", name: "Opening view.png", version: 3, data: current),
                     File(id: "previous", name: "Opening view.png", version: 2, data: prior)]
        for scale in [CGFloat(1), 1.8] {
            for mode in [ColorScheme.light, .dark] {
                try await comparePictures(files, scale: scale, mode: mode)
            }
        }
    }

    private func comparePictures(_ files: [File], scale: CGFloat, mode: ColorScheme) async throws {
        try await page(files, scale: scale, mode: mode) { host, desk in
            try await self.show(host, desk, [0])
            let label = "\(Int(scale * 100))-\(mode)"
            try self.capture(host, "picture-\(label)", scale: scale)
            desk.viewing = nil
            try await host.wait("the picture to close") { host.views(InspectionDrawing.Picture.self).isEmpty }
            try await self.show(host, desk, [0, 1])
            let pictures = host.views(InspectionDrawing.Picture.self)
            XCTAssertEqual(pictures.compactMap(\.image).count, 2)
            XCTAssertEqual(Set(pictures.compactMap { $0.image?.size.width }).count, 2)
            XCTAssertTrue(pictures.allSatisfy { $0.visibleRect.height >= 180 && $0.visibleRect.width >= 240 })
            try self.capture(host, "compare-\(label)", scale: scale)
        }
    }

    func testReadOnlyRequestCanInspectAndCompareWithoutAnAnswerBar() async throws {
        let files = [File(id: "current", name: "sample.png", version: 3, data: try PageClip.sheet(width: 550, height: 310)),
                     File(id: "prior", name: "sample.png", version: 2, data: try PageClip.sheet(width: 310, height: 550))]
        let fixture = try OwnerFixture { Self.serve($0, $1, $2, files) }
        try await fixture.withSession { scope in
            fixture.device.permit(40)
            for state in ["answered", "canceled", "pending"] {
                let status = state == "pending" ? "open" : "answered"
                let entry = try InboxEntry(wire(fixtureEntry("request", "request-1", status: status)))
                let desk = RequestDesk.of(fixture.client, RequestTarget(entry))
                defer { desk.revoke() }
                var row = requestRow(withReview: false)
                row["state"] = state
                row["owner_actions"] = []
                row[status == "open" ? "inspection_targets" : "previous_inspection_targets"] = files.map(\.record)
                let form = try OwnerRequest(entry: entry, request: wire(row), review: .null)
                try await desk.install(form, for: scope)
                let session = AnswerSession(desk: desk)
                let host = HostedView(AnswerStrip(session: session))
                defer { host.close() }
                try await self.show(host, desk, state == "canceled" ? [0, 1] : [0])
                let buttons = host.views(DecisionButton.self)
                XCTAssertEqual(buttons.map(\.title), ["Close viewer"])
                XCTAssertTrue(session.gate.current())
                XCTAssertTrue(desk.inspected.isEmpty)
                XCTAssertThrowsError(try desk.plan(.answer))
                desk.closeViewer(session.gate)
                XCTAssertFalse(session.gate.current())
            }
        }
    }

    /// CL-1023: the file of a request is read once more, and then the owner can go on.
    func testAFileOfARequestIsReadOnceMore() async throws {
        let file = File(id: "current", name: "sample.png", version: 3, data: try PageClip.sheet(width: 550, height: 310))
        for count in 1...2 {
            let trouble = FileTrouble(Array(repeating: .cut, count: count), size: file.data.count)
            try await page([file], scale: 1, first: trouble.answer) { host, desk in
                desk.look(at: [0])
                if count == 2 { try await self.goOn(host, trouble) }
                try await host.wait("the file") { !host.views(InspectionDrawing.Picture.self).isEmpty || host.shows("This file could not be shown") }
                XCTAssertEqual(trouble.permits.values.count, count + 1)
                XCTAssertFalse(host.shows("This file could not be shown"))
                XCTAssertTrue(desk.inspected.isEmpty)
            }
        }
    }

    private func goOn(_ host: HostedView, _ trouble: FileTrouble) async throws {
        try await host.wait("the reason") { host.shows("The file did not arrive. Checklist tried twice.") }
        XCTAssertEqual(trouble.permits.values.count, 2)
        try await host.press("Try again")
    }

    func testTextOfTheOriginalFollowsTheReadersTextSize() async throws {
        let lines = (1...400).map { "Line \($0) of the original text" }.joined(separator: "\n")
        let file = File(id: "notes", name: "notes.txt", version: 2, data: Data(lines.utf8))
        var heights: [CGFloat] = []
        for scale in [CGFloat(1), 1.8] {
            try await page([file], scale: scale) { host, desk in
                try await self.show(host, desk, [0], text: true)
                heights.append(try XCTUnwrap(self.textDocument(host)).bounds.height)
                try self.capture(host, "text-\(Int(scale * 100))", scale: scale)
            }
        }
        XCTAssertGreaterThan(heights[1], 1.6 * heights[0])
    }
}
