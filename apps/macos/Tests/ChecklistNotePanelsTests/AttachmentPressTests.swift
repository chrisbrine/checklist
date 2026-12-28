import ChecklistNotePanels
import ChecklistOwner
import ChecklistTicketIntents
import ChecklistTransport
import CryptoKit
import SwiftUI
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews
@testable import ChecklistTrustedControls

@MainActor
final class AttachmentPressTests: XCTestCase {
    func testStaleTicketRefusesUpload() async throws {
        try await checkStaleDrop(refreshBeforeDrop: false)
    }

    func testDropDuringUnpaintedRefreshRefusesUpload() async throws {
        try await checkStaleDrop(refreshBeforeDrop: true)
    }

    private func checkStaleDrop(refreshBeforeDrop: Bool) async throws {
        let server = AttachmentServer()
        let fixture = try server.fixture()
        try await fixture.withSession { _ in
            if refreshBeforeDrop { server.revisions.add(6) }
            let view = try await mount(fixture, server, revision: "5")
            defer { view.close() }
            if !refreshBeforeDrop { server.revisions.add(6) }
            try await pressUpload(view)
            try await view.wait("stale selection refused") { view.shows(ownerIssue(WatchIssue.changed)) }
            XCTAssertFalse(fixture.requests("/v1/projects/p/tickets/t1").isEmpty)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            XCTAssertTrue(fixture.requests("/v1/projects/p/uploads").isEmpty)
            XCTAssertTrue(fixture.requests(server.addPath).isEmpty)
            try await view.press("Remove " + server.name)
            try await view.wait("staged file removed") { !view.shows(server.name) }
        }
    }

    func testHeldAttachmentRejectsSecondPress() async throws {
        let server = AttachmentServer()
        let fixture = try server.fixture()
        try await fixture.withSession { _ in
            server.revisions.add(6)
            let view = try await mount(fixture, server, revision: "6")
            defer { view.close() }
            fixture.device.permit(2)
            server.held.hold()
            defer { server.held.goOn() }
            try await pressUpload(view)
            try await view.wait("signed attachment waiting for its reply") { server.held.isAsked }
            let button = try XCTUnwrap(view.views(DecisionButton.self).first { $0.key == "attach-upload" })
            XCTAssertFalse(button.isEnabled)
            XCTAssertFalse(button.accessibilityPerformPress())
            XCTAssertEqual(server.changes.values, [])
            XCTAssertEqual(fixture.requests(server.addPath).count, 1)
            server.held.goOn()
            try await view.wait("committed and acknowledged") {
                server.changes.values.count == 1 && view.isEnabled("Choose files…")
            }
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 2)
            XCTAssertEqual(fixture.requests("/v1/projects/p/uploads").count, 1)
            XCTAssertEqual(fixture.requests(server.putPath).map(\.body), [server.bytes])
            XCTAssertEqual(fixture.requests(server.addPath).count, 1)
            let signed = try XCTUnwrap(fixture.requests(server.addPath).first)
            XCTAssertEqual(signed.fields["expected_revision"] as? Int, 6)
            XCTAssertEqual(signed.fields["expected_sha256"] as? String, server.bytes.ownerDigest)
            XCTAssertEqual(signed.fields["task_id"] as? String, "t1")
            XCTAssertEqual(signed.fields["staged_upload"] as? String, server.upload)
            let pending = try await fixture.client.pendingCommandIDs(includeSettledFeatures: true)
            XCTAssertEqual(pending, [])
        }
    }

    private func mount(_ fixture: OwnerFixture, _ server: AttachmentServer, revision: String) async throws -> HostedView {
        let displayed = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID(revision))
        let file = FileManager.default.temporaryDirectory.appending(path: server.name)
        try server.bytes.write(to: file, options: .withoutOverwriting)
        defer { try? FileManager.default.removeItem(at: file) }
        let provider = NoteFormProvider(client: fixture.client, onDidChange: { server.changes.add(1) })
        let selection = TicketSelectionIntent(project: displayed.project, target: .ticket(displayed.id), revision: displayed.revision)
        provider.dropCoordinator.handleDrop([file], selection: selection)
        let form = try XCTUnwrap(provider.form(for: .filesAdd(displayed), entry: .page, close: {}))
        let gate = StripGuard(visible: { _ in true })
        gate.current = { true }
        let view = HostedView(form.environment(\.commitGuard, gate).background(StripSurface(gate: gate)))
        do {
            try await view.wait("dropped file staged") {
                view.views(DecisionButton.self).contains { $0.key == "attach-upload" && $0.isEnabled }
            }
            return view
        } catch {
            view.close()
            throw error
        }
    }

    private func pressUpload(_ view: HostedView) async throws {
        let button = try XCTUnwrap(view.views(DecisionButton.self).first { $0.key == "attach-upload" })
        button.gate?.focus(button.key)
        try await Task.sleep(for: .milliseconds(550))
        XCTAssertTrue(button.accessibilityPerformPress())
    }
}

private struct AttachmentServer: Sendable {
    let bytes = Data("synthetic attachment".utf8)
    let name = UUID().uuidString.lowercased() + ".txt"
    let upload = UUID().uuidString.lowercased()
    let object = UUID().uuidString.lowercased()
    let series = UUID().uuidString.lowercased()
    let grant = UUID().uuidString.lowercased()
    let held = HeldReplies()
    let changes = Record<Int>()
    let revisions = Record<Int>()
    let addPath = "/v1/commands/attachment_add"
    var putPath: String { "/checklist-managed/staging/\(upload)/\(name)" }

    func fixture() throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            switch (request.method, request.path) {
            case ("GET", "/v1/projects/p/tickets/t1"):
                OwnerFixture.respond(reply, data: ["id": "t1", "project_id": "p", "revision": revisions.values.last ?? 5])
            case ("POST", "/v1/projects/p/uploads"):
                OwnerFixture.accept(request, using: service, reply, data: reservation(service))
            case ("PUT", putPath):
                reply.send(request.body == bytes && request.headers["x-checklist-grant"] == grant ? 200 : 403)
            case ("POST", addPath):
                held.answer { OwnerFixture.accept(request, using: service, reply, data: receipt) }
            default: return false
            }
            return true
        }
    }

    private func reservation(_ service: ScriptedService) -> [String: Any] {
        let expiry = ISO8601DateFormatter().string(from: .now.addingTimeInterval(120))
        let headers = ["content-length": String(bytes.count), "x-checklist-grant": grant,
                       "x-amz-checksum-sha256": Data(SHA256.hash(data: bytes)).base64EncodedString()]
        return ["upload_id": upload, "object_id": object, "object_series_id": series, "object_version": 1,
                "sha256": bytes.ownerDigest, "size": bytes.count, "state": "reserved", "expires_at": expiry,
                "transfer": ["url": service.origin.description + putPath + "?grant=fixture",
                             "expires_at": expiry, "headers": headers]]
    }

    private var receipt: [String: Any] {
        ["id": series, "project_id": "p", "task_id": "t1", "object_id": object, "object_version": 1,
         "name": name, "sha256": bytes.ownerDigest, "size": bytes.count, "mode": "managed", "availability": "available"]
    }
}
